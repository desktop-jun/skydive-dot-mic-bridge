//! WebView2 画面と Rust の間の JSON 契約（Win32 非依存の純粋処理）.
//!
//! - Rust → 画面: [`UiModel`]（[`DashboardSnapshot`] から組み立てた表示専用の値）
//! - 画面 → Rust: [`UiAction`]。[`decide`] で現在のスナップショットに照らして検証し、
//!   許可できるものだけを [`UiEffect`] にする。画面側の表示状態は信用しない。

use serde::{Deserialize, Serialize};
use smb_core::config::{DEFAULT_SKYDIVE_LAUNCH_SHORTCUT, MAX_LISTENING_MINUTES_CEILING};
use smb_core::identity::TxSlot;
use smb_core::mode::{AudioRoutingStatus, TxMode};
use smb_core::status::{
    Attention, BridgeVisualState, FeedbackKind, NextPress, NoActionReason, PressFeedback,
};
use smb_core::target::{SkydiveState, TargetResult};

use crate::locale::Language;
use crate::model::{
    guard_trigger_label, DashboardSnapshot, DetectionState, IdentityBadge, LogEntry, LogLevel,
    TxCardView, AUDIO_PATH_NOTE,
};
use crate::runtime::RuntimeCommand;
use crate::APP_VERSION;

/// 表示名の最大文字数。
pub const MAX_NAME_CHARS: usize = 32;

/// 画面から届く操作。`type` で区別する。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(missing_docs)] // 各フィールドは画面が送る JSON のキー（下の操作の説明を参照）
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum UiAction {
    /// 画面の読み込み完了（全内容の再送を要求する）。
    Ready,
    /// Dry-Run。
    SetDryRun { enabled: bool },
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
    /// 「下ボタンを押して許可」を始める。
    BeginPressToConsent,
    /// 「下ボタンを押して許可」の待機を取り消す。
    CancelPressToConsent,
    /// 「下ボタンで Skydive を操作」の ON/OFF。
    SetReceiverButtonControl { enabled: bool },
    /// 受信機の許可を取り消す。
    RevokeReceiverConsent,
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
    /// 全内容を再送する。
    Resend,
    /// 匿名ログをクリップボードへコピーする。
    CopyLog,
    /// アプリを安全終了する。
    Exit,
}

/// 画面からの JSON を解釈する。
pub fn parse_action(json: &str) -> Result<UiAction, String> {
    serde_json::from_str(json).map_err(|error| format!("不明な操作です: {error}"))
}

fn card(snapshot: &DashboardSnapshot, slot: u8) -> Result<(TxSlot, &TxCardView), String> {
    match slot {
        1 => Ok((TxSlot::Tx1, &snapshot.tx_cards[0])),
        2 => Ok((TxSlot::Tx2, &snapshot.tx_cards[1])),
        _ => Err(format!("TX の指定が不正です: {slot}")),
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
/// この 1 台を登録した）場合だけ。受信機単位の許可は専用の欄で扱う。
fn shows_card(card: &TxCardView) -> bool {
    card.connected && card.identity != IdentityBadge::ReceiverConsent
}

/// 秒に切り上げる（ミリ秒のままだと 200ms ごとに全体を再送してしまう）。
fn seconds(ms: Option<u64>) -> Option<u64> {
    ms.map(|ms| ms.div_ceil(1000))
}

/// 操作を現在のスナップショットに照らして検証する。
pub fn decide(action: UiAction, snapshot: &DashboardSnapshot) -> Result<UiEffect, String> {
    use RuntimeCommand as C;
    const NEEDS_CONFIRM: &str = "確認が必要な操作です。画面の確認ダイアログから実行してください";
    let command = match action {
        UiAction::Ready => return Ok(UiEffect::Resend),
        UiAction::CopyLog => return Ok(UiEffect::CopyLog),
        UiAction::Exit => return Ok(UiEffect::Exit),
        UiAction::SetDryRun { enabled } => C::SetDryRun(enabled),
        UiAction::SetSmartSinglePress { enabled } => C::SetSmartSinglePress(enabled),
        UiAction::SetTxMode { slot, mode } => {
            let (slot, card) = card(snapshot, slot)?;
            if !card.can_toggle_mode {
                return Err("確認できていないマイクは切り替えられません".to_string());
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
                return Err("確認できていないマイクには名前を付けられません".to_string());
            }
            let name = name.trim();
            if name.chars().count() > MAX_NAME_CHARS {
                return Err(format!("名前は {MAX_NAME_CHARS} 文字以内にしてください"));
            }
            C::SetTxDisplayName {
                slot,
                name: (!name.is_empty()).then(|| name.to_string()),
            }
        }
        UiAction::RegisterTx { slot, confirmed } => {
            let (slot, card) = card(snapshot, slot)?;
            if !card.can_reconfirm_register {
                return Err("いまは登録できません".to_string());
            }
            if register_needs_confirm(card) && !confirmed {
                return Err(NEEDS_CONFIRM.to_string());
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
                    "Skydive 操作は確認中か、すでに有効化されています（画面の表示を確認してください）"
                        .to_string(),
                );
            }
            C::EnableSkydiveHelper
        }
        UiAction::DisableSkydiveHelper => {
            if !snapshot.skydive_helper.is_connected() {
                return Err("Skydive 操作ヘルパーは接続されていません".to_string());
            }
            C::DisableSkydiveHelper
        }
        UiAction::SetShortcut { shortcut } => C::SetLaunchShortcut { shortcut },
        UiAction::BeginPressToConsent => {
            if !snapshot.consent.can_begin {
                return Err("いまは許可の手順を始められません".to_string());
            }
            C::BeginPressToConsent
        }
        UiAction::CancelPressToConsent => {
            if !snapshot.consent.pending {
                return Err("許可の待ち受けはしていません".to_string());
            }
            C::CancelPressToConsent
        }
        UiAction::SetReceiverButtonControl { enabled } => {
            if !snapshot.consent.has_consent {
                return Err("先に「下ボタンを押して許可」を行ってください".to_string());
            }
            C::SetReceiverButtonControl(enabled)
        }
        UiAction::RevokeReceiverConsent => {
            if !snapshot.consent.has_consent {
                return Err("取り消せる許可はありません".to_string());
            }
            C::RevokeReceiverConsent
        }
        UiAction::SetMaxListeningMinutes { minutes } => {
            if minutes.is_some_and(|m| m == 0 || m > MAX_LISTENING_MINUTES_CEILING) {
                return Err(format!(
                    "上限時間は 1〜{MAX_LISTENING_MINUTES_CEILING} 分で入力してください"
                ));
            }
            C::SetMaxListeningMinutes(minutes)
        }
        UiAction::DismissGuardWarning => {
            if !can_dismiss_warning(snapshot) {
                return Err("確認済みにする警告はありません".to_string());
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
    log_text(entries, Language::current())
}

fn log_text(entries: &[LogEntry], lang: Language) -> String {
    entries
        .iter()
        .map(|entry| {
            format!(
                "[{:>4}:{:03}] [{}] {}",
                entry.timestamp_ms / 1000,
                entry.timestamp_ms % 1000,
                lang.label(entry.level.tag()),
                lang.message(&entry.message)
            )
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// 画面へ送る内容。残り時間は秒単位で、それ以外の時刻は含めない
/// （変化がなければ送らないため）。
#[derive(Debug, Serialize)]
pub struct UiModel {
    version: &'static str,
    dry_run: bool,
    rx: UiBadge,
    /// 受信機が音声経路を報告したときだけ。
    audio: Option<UiBadge>,
    audio_note: String,
    status: UiStatus,
    consent: UiConsent,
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
struct UiConsent {
    has_consent: bool,
    button_control: bool,
    pending: bool,
    remaining_s: Option<u64>,
    can_begin: bool,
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

impl UiBadge {
    fn localized(self, lang: Language) -> Self {
        Self {
            text: lang.message(&self.text),
            hint: lang.message(&self.hint),
            tone: self.tone,
        }
    }
}

fn rx_badge(s: &DashboardSnapshot) -> UiBadge {
    let hint = s.rx.summary_line();
    if !s.rx.connected {
        badge("受信機 未接続", "muted", hint)
    } else if s.rx_count > 1 {
        badge(format!("受信機 {} 台", s.rx_count), "warn", hint)
    } else {
        badge("受信機 接続中", "ok", hint)
    }
}

fn audio_badge(s: &DashboardSnapshot) -> Option<UiBadge> {
    if s.audio_path.is_unverified() {
        return None;
    }
    let (text, tone) = match s.audio_path.status {
        AudioRoutingStatus::MonoMixed => ("音声: 受信機で混合", "warn"),
        AudioRoutingStatus::StereoIndependent => ("音声: ステレオ独立", "ok"),
        AudioRoutingStatus::SafetyTrackMixed => ("音声: Safety Track混合", "warn"),
        AudioRoutingStatus::Unverified => return None,
    };
    Some(badge(text, tone, s.audio_path.detail()))
}

fn attention_key(attention: Attention) -> &'static str {
    match attention {
        Attention::PressToConsent => "press_to_consent",
        Attention::GrantConsent => "grant_consent",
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
        NextPress::GrantConsent => "grant_consent",
        NextPress::Nothing => "nothing",
    }
}

fn status_view(s: &DashboardSnapshot, lang: Language) -> UiStatus {
    UiStatus {
        key: s.status.state.key(),
        color_name: s.status.state.color_name(),
        color: format!("#{:06x}", s.status.state.rgb()),
        label: lang.label(s.status.state.label_ja()),
        headline: lang.message(&s.status.headline_ja),
        next_press: lang.message(&s.status.next_press_ja),
        next_press_key: next_press_key(s.status.next_press),
        attention: s.status.attention.map(attention_key),
        can_dismiss: s.status.state == BridgeVisualState::StopUnconfirmedAlert,
    }
}

fn feedback_view(feedback: &PressFeedback, lang: Language) -> UiFeedback {
    UiFeedback {
        kind: match feedback.kind {
            FeedbackKind::Done => "done",
            FeedbackKind::NothingDone => "nothing_done",
            FeedbackKind::Warning => "warning",
            FeedbackKind::ConsentGranted => "consent_granted",
        },
        reason: feedback.reason.map(NoActionReason::key),
        message: lang.message(&feedback.message_ja),
    }
}

/// HID だけの接続では電池やケースの状態が届かないことの補足。
fn telemetry_note(s: &DashboardSnapshot) -> Option<&'static str> {
    (s.rx.connected && s.tx_cards.iter().all(|card| card.battery.is_none()))
        .then_some("この接続方法では、マイクの電池残量とケースへの出し入れは表示されません。")
}

fn tx_view(slot: u8, card: &TxCardView, lang: Language) -> UiTx {
    let badge = match &card.identity {
        IdentityBadge::SerialVerified { masked_serial } => badge(
            format!("シリアル確認済 {masked_serial}"),
            "ok",
            card.identity.label(),
        ),
        IdentityBadge::ManualVerified { .. } => badge("登録済み", "ok", card.identity.label()),
        IdentityBadge::ReceiverConsent => badge("下ボタン許可済", "ok", card.identity.label()),
        IdentityBadge::Ambiguous { .. } => {
            badge("特定できないため停止中", "warn", card.identity.label())
        }
        IdentityBadge::Unknown { .. } => badge("未登録のため停止中", "warn", card.identity.label()),
        IdentityBadge::NotConnected => badge("未接続", "muted", card.identity.label()),
    };
    let mode_reason = if card.can_toggle_mode {
        String::new()
    } else {
        match &card.identity {
            IdentityBadge::NotConnected => "マイクが接続されると切り替えられます".to_string(),
            IdentityBadge::Ambiguous { reason } => reason.clone(),
            _ => "このマイクを登録すると切り替えられます".to_string(),
        }
    };
    UiTx {
        slot,
        slot_label: card.slot_label.clone(),
        name: if card.display_name_is_user_set {
            card.display_name.clone()
        } else {
            lang.message(&card.display_name)
        },
        user_name: if card.display_name_is_user_set {
            card.display_name.clone()
        } else {
            String::new()
        },
        can_rename: card.tx_id.is_some(),
        connected: card.connected,
        badge: badge.localized(lang),
        battery: card.battery.map(|b| UiBattery {
            gauge_raw: b.gauge_raw,
            charging: b.charging,
            label: lang.message(&b.short_label()),
            text: lang.message(&b.text()),
        }),
        mode: match card.mode {
            TxMode::Normal => UiMode::Normal,
            TxMode::Skydive => UiMode::Skydive,
        },
        can_mode: card.can_toggle_mode,
        mode_reason: lang.message(&mode_reason),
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
        "読めない理由: Skydive は管理者権限で動いています。「Skydive に接続…」を押すと読めるようになります。"
    } else if s.skydive_mic_active == Some(true) {
        "読めない理由: Skydive はマイクを使っていますが、止めるボタンを特定できません。Skydive の画面で止めてください。"
    } else {
        "読めない理由: 表示の切り替え中か、このアプリが知らない画面です。数秒待つか、Skydive の画面を確認してください。"
    }
}

fn skydive_view(s: &DashboardSnapshot, lang: Language) -> UiSkydive {
    let (key, text, tone) = match s.skydive.state {
        SkydiveState::NotRunning => ("not_running", "画面に出ていません", "muted"),
        SkydiveState::IdleNotListening => ("idle", "待機中", "ok"),
        SkydiveState::Listening => ("listening", "聞き取り中", "accent"),
        SkydiveState::TaskRunning => ("task_running", "作業中", "accent"),
        SkydiveState::Unknown => ("unknown", "状態を確認できません", "warn"),
    };
    UiSkydive {
        key,
        text: lang.label(text),
        tone,
        reason: lang.message(&s.skydive.reason),
        active: matches!(
            s.skydive.state,
            SkydiveState::Listening | SkydiveState::TaskRunning
        ),
        // 状態不明のときは、直近の操作より「なぜ読めないか」を優先して出す。
        last: if s.skydive.state == SkydiveState::Unknown {
            Some(lang.message(unknown_cause_ja(s)))
        } else {
            s.skydive
                .last_result
                .as_ref()
                .map(|result| lang.message(&last_result_text(result)))
        },
    }
}

/// 直近の操作とその結果（Skydive カードの 1 行）。
fn last_result_text(result: &crate::model::ActionResultView) -> String {
    let outcome = match result.result {
        TargetResult::Confirmed => "確認済み",
        TargetResult::Unconfirmed(_) => "未確認",
        TargetResult::Rejected(_) => "実行せず",
    };
    let dry = if result.dry_run { "（Dry-Run）" } else { "" };
    let action = match result.action {
        "start_listening" => "聞き取り開始",
        "stop_listening" => "聞き取り停止",
        "stop_task" => "タスク停止",
        other => other,
    };
    format!("最後に押したとき: {action} → {outcome}{dry}。")
}

impl UiModel {
    /// スナップショットから画面表示用の値を作る。
    pub fn from_snapshot(s: &DashboardSnapshot) -> Self {
        Self::for_language(s, Language::current())
    }

    fn for_language(s: &DashboardSnapshot, lang: Language) -> Self {
        let detection = [&s.detection.hid, &s.detection.bulk]
            .into_iter()
            .map(|status| UiDetection {
                name: lang.label(status.method.label()),
                state: lang.label(status.state.label()),
                tone: match status.state {
                    DetectionState::Ready => "ok",
                    DetectionState::Error => "danger",
                    DetectionState::Unverified => "warn",
                    DetectionState::NotBound | DetectionState::NotPresent => "muted",
                },
                detail: lang.message(&status.detail),
            })
            .collect();
        Self {
            version: APP_VERSION,
            dry_run: s.dry_run,
            rx: rx_badge(s).localized(lang),
            audio: audio_badge(s).map(|b| b.localized(lang)),
            audio_note: format!(
                "{} — {} {}",
                lang.label(s.audio_path.headline()),
                lang.label(s.audio_path.detail()),
                lang.label(AUDIO_PATH_NOTE)
            ),
            status: status_view(s, lang),
            consent: UiConsent {
                has_consent: s.consent.has_consent,
                button_control: s.consent.button_control,
                pending: s.consent.pending,
                remaining_s: seconds(s.consent.pending_remaining_ms),
                can_begin: s.consent.can_begin,
            },
            feedback: s.last_feedback.as_ref().map(|f| feedback_view(f, lang)),
            listening: UiListening {
                max_minutes: s.listening_limit.max_minutes,
                remaining_s: seconds(s.listening_limit.remaining_ms),
                text: lang.message(&s.listening_limit.text()),
            },
            tx: s
                .tx_cards
                .iter()
                .zip(1u8..)
                .filter(|(card, _)| shows_card(card))
                .map(|(card, slot)| tx_view(slot, card, lang))
                .collect(),
            note: telemetry_note(s).map(|text| lang.label(text)),
            skydive: skydive_view(s, lang),
            skydive_helper: UiSkydiveHelper {
                status: s.skydive_helper.state.key(),
                pid: s.skydive_helper.pid,
                detail_ja: lang.message(&s.skydive_helper.detail_ja),
            },
            skydive_permission_required: s.skydive_permission_required,
            skydive_mic_active: s.skydive_mic_active,
            guard: s
                .guard_warning
                .as_ref()
                .filter(|warning| warning.active)
                .map(|warning| {
                    lang.message(&format!(
                        "聞き取り停止を確認できませんでした（{}）。Skydive の画面で状態を確認してください。",
                        guard_trigger_label(warning.trigger)
                    ))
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
                    label: lang.message(&line.label),
                    state: lang.message(&line.state_label),
                    tone: match line.state_label.as_str() {
                        "確認済み" => "ok",
                        "未確認" => "warn",
                        _ => "muted",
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
                    level: lang.label(entry.level.tag()),
                    warning: entry.level == LogLevel::Warning,
                    message: lang.message(&entry.message),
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
    page_for(Language::current())
}

fn page_for(lang: Language) -> String {
    include_str!("../assets/index.html")
        .replace("lang=\"ja\"", &format!("lang=\"{}\"", lang.tag()))
        .replace("/*__I18N__*/", include_str!("../assets/i18n.js"))
        .replace("/*__STYLE__*/", include_str!("../assets/style.css"))
        .replace("/*__SCRIPT__*/", include_str!("../assets/app.js"))
}

#[cfg(test)]
mod tests {
    use super::*;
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
            A::BeginPressToConsent,
            A::CancelPressToConsent,
            A::SetReceiverButtonControl { enabled: false },
            A::RevokeReceiverConsent,
            A::SetMaxListeningMinutes { minutes: Some(10) },
            A::SetMaxListeningMinutes { minutes: None },
            A::DismissGuardWarning,
            A::SetAutostart { enabled: true },
            A::ExportDiagnostics,
            A::CopyLog,
            A::Exit,
        ]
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
        let s = snapshot(true);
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
        let s = snapshot(true);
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
    fn consent_actions_reach_the_worker_only_when_the_snapshot_allows_them() {
        use RuntimeCommand as C;
        use UiAction as A;
        let mut s = snapshot(true);
        s.consent = Default::default();
        for action in [
            A::BeginPressToConsent,
            A::CancelPressToConsent,
            A::SetReceiverButtonControl { enabled: true },
            A::RevokeReceiverConsent,
        ] {
            assert!(decide(action.clone(), &s).is_err(), "{action:?}");
        }
        s.consent.can_begin = true;
        assert_eq!(
            command(A::BeginPressToConsent, &s),
            Ok(C::BeginPressToConsent)
        );
        s.consent.pending = true;
        assert_eq!(
            command(A::CancelPressToConsent, &s),
            Ok(C::CancelPressToConsent)
        );
        s.consent.has_consent = true;
        assert_eq!(
            command(A::SetReceiverButtonControl { enabled: false }, &s),
            Ok(C::SetReceiverButtonControl(false))
        );
        assert_eq!(
            command(A::RevokeReceiverConsent, &s),
            Ok(C::RevokeReceiverConsent)
        );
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
        let model = UiModel::for_language(&s, Language::Japanese);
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
    fn home_puts_skydive_first_and_names_the_connect_step_plainly() {
        let html = include_str!("../assets/index.html");
        let at = |needle: &str| html.find(needle).unwrap_or_else(|| panic!("{needle}"));
        // 並び: 状態カード → Skydive（接続・状態・マイクの使用）→ マイクの下ボタン。
        let hero = at("id=\"hero\"");
        let skydive = at("id=\"skydive-title\"");
        let connect = at("id=\"sky-helper\"");
        let state = at("id=\"sky-state\"");
        let mic_use = at("id=\"sky-mic\"");
        let button = at("id=\"consent\"");
        assert!(hero < skydive && skydive < connect && connect < state);
        assert!(state < mic_use && mic_use < button);
        // 接続のボタンは、どちらも「Skydive に接続…」と書く。
        for id in ["id=\"hero-enable-helper\"", "id=\"enable-helper\""] {
            let rest = &html[at(id)..];
            let tag = &rest[..rest.find("</button>").expect("button end")];
            assert!(tag.ends_with(">Skydive に接続…"), "{tag}");
        }
        // 内部の用語は画面のラベルに出さない（説明の中でだけ「ヘルパー」と呼ぶ）。
        assert!(!html.contains("操作ヘルパー"));
        assert!(!html.contains("有効にする"));
    }

    #[test]
    fn an_unreadable_skydive_says_why_and_what_to_do() {
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;
        let skydive_line = |s: &DashboardSnapshot| {
            let model = UiModel::for_language(s, Language::Japanese);
            let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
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
    fn model_carries_status_feedback_consent_and_limit() {
        let mut s = snapshot(true);
        s.status.state = BridgeVisualState::Listening;
        s.status.next_press = NextPress::StopListening;
        s.last_feedback = Some(PressFeedback::nothing_done(NoActionReason::Paused));
        s.consent.pending = true;
        s.consent.pending_remaining_ms = Some(29_001);
        s.listening_limit.max_minutes = Some(5);
        s.listening_limit.remaining_ms = Some(299_999);
        s.press_seq = 3;
        let model = UiModel::for_language(&s, Language::Japanese);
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
        assert_eq!(model.consent.remaining_s, Some(30));
        assert_eq!(model.listening.max_minutes, Some(5));
        assert_eq!(model.listening.remaining_s, Some(300));
        assert_eq!(model.press, 3);
    }

    #[test]
    fn model_is_resent_only_when_a_visible_value_changes() {
        let mut s = snapshot(true);
        s.consent.pending_remaining_ms = Some(30_000);
        let before = UiModel::from_snapshot(&s).to_json();
        s.now_ms += 200;
        s.consent.pending_remaining_ms = Some(29_800);
        assert_eq!(before, UiModel::from_snapshot(&s).to_json());
        s.consent.pending_remaining_ms = Some(29_000);
        assert_ne!(before, UiModel::from_snapshot(&s).to_json());
    }

    #[test]
    fn transmitter_cards_appear_only_for_observed_transmitters() {
        let mut s = snapshot(true);
        assert!(UiModel::from_snapshot(&s).tx.is_empty());
        assert!(UiModel::from_snapshot(&s).note.is_some());

        // 受信機単位の許可は専用の欄で扱い、カードにしない。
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
            log_text(&entries, Language::Japanese),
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
            let tag = &tag[..tag.find('>').expect("tag end")];
            assert!(tag.contains("aria-label=\""), "{tag}");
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

    #[test]
    fn display_language_changes_words_but_not_controls_or_user_data() {
        let mut s = snapshot(true);
        s.tx_cards[0].connected = true;
        s.tx_cards[0].display_name_is_user_set = true;
        s.tx_cards[0].display_name = "準備 OK".to_string();
        s.settings.config_path = r"C:\マイク 1\config.json".to_string();
        s.skydive_helper = crate::model::SkydiveHelperView::connected(4242);
        s.last_feedback = Some(PressFeedback::nothing_done(NoActionReason::Paused));
        let ja = UiModel::for_language(&s, Language::Japanese);
        for (lang, rx, mic) in [
            (Language::Japanese, "受信機 接続中", "マイク 1"),
            (Language::English, "Receiver connected", "Mic 1"),
            (Language::Simplified, "接收器已连接", "麦克风 1"),
            (Language::Traditional, "接收器已連接", "麥克風 1"),
        ] {
            let m = UiModel::for_language(&s, lang);
            assert_eq!(m.rx.text, rx);
            assert_eq!(m.tx[0].name, "準備 OK");
            assert_eq!(m.tx[0].user_name, "準備 OK");
            assert_eq!(m.settings.config_path, s.settings.config_path);
            assert_eq!(m.settings.shortcut, ja.settings.shortcut);
            assert_eq!(m.status.key, ja.status.key);
            assert_eq!(m.status.next_press_key, ja.status.next_press_key);
            assert_eq!(m.consent.can_begin, ja.consent.can_begin);
            assert_eq!(m.log[0].message, "</script>");
            assert!(m.skydive_helper.detail_ja.contains("4242"));
            assert_eq!(lang.message("マイク 1"), mic);
            if lang != Language::Japanese {
                assert_ne!(m.status.headline, ja.status.headline);
                assert_ne!(m.status.next_press, ja.status.next_press);
                let feedback = m.feedback.unwrap();
                assert_ne!(
                    feedback.message,
                    s.last_feedback.as_ref().unwrap().message_ja
                );
            }
            let page = page_for(lang);
            assert!(page.contains(&format!("<html lang=\"{}\">", lang.tag())));
            assert!(!page.contains("__I18N__"));
        }
    }

    #[test]
    fn translates_nested_messages_and_preserves_values() {
        let en = Language::English;
        let text = en.message("最後に押したとき: 聞き取り停止 → 未確認（Dry-Run）。");
        assert_eq!(text, "Last press: Stop listening → Unverified (dry run).");
        let m = UiModel::for_language(&snapshot(true), en);
        assert!(m.rx.hint.contains("TX detected: 0 / 2"));
        assert!(m.rx.hint.contains("DJI Mic Mini 2S"));
        assert!(!m.rx.hint.contains("接続中"));
        let err = en.message("名前は 32 文字以内にしてください");
        assert_eq!(err, "Use up to 32 characters for the name.");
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
