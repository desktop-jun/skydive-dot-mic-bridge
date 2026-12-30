//! UI 表示用ビューモデル（Win32 非依存の純粋データと整形処理）.
//!
//! ここには OS 操作・エンジン操作・設定保存を一切置かない。`runtime.rs` が収集した
//! 事実から [`build_snapshot`] で [`DashboardSnapshot`] を組み立て、`ui.rs` がその
//! 内容をそのまま描画する。未確認の状態を「動作済み」と見せないための文言はすべて
//! このモジュールの純粋関数で生成し、単体テストで固定する。

use std::collections::VecDeque;

use smb_core::capabilities::{Capability, CapabilityMatrix, SupportState};
use smb_core::config::AppConfig;
use smb_core::identity::{TxAttribution, TxId, TxObservation, TxSlot};
use smb_core::mode::{AudioRoutingStatus, TxMode};
use smb_core::status::{
    derive_bridge_status, BridgeStatus, BridgeVisualState, PressFeedback, PressReadiness,
    StatusFacts,
};
use smb_core::target::{GuardTrigger, SkydiveState, TargetResult};
use smb_core::telemetry::TxTelemetry;
use smb_core::{tr, trf};
use smb_dji::duml::ReceiverModel;
use smb_skydive::helper_backend::HelperStatus;
use smb_skydive::shortcut::ShortcutSpec;
use smb_skydive::uia::StateReport;

/// ログリングバッファの既定容量。
pub const LOG_RING_CAPACITY: usize = 200;

/// 音声経路バナーに必ず添える注記。音声経路（テレメトリ）と操作モードの分離。
pub const AUDIO_PATH_NOTE: &str = "受信機の出力内容です。操作モードとは別に扱います。";

/// [`AUDIO_PATH_NOTE`] を表示言語で返す。
pub fn audio_path_note() -> &'static str {
    tr!(
        AUDIO_PATH_NOTE,
        "This reflects the receiver's output, not the lower-button setting."
    )
}

/// ドライバーを変更しないことの明示文。
pub const NO_DRIVER_CHANGE_NOTE: &str =
    "このアプリは Windows ドライバー・DJI 機器設定・Windows オーディオ設定を変更しません。";

/// [`NO_DRIVER_CHANGE_NOTE`] を表示言語で返す。
pub fn no_driver_change_note() -> &'static str {
    tr!(
        NO_DRIVER_CHANGE_NOTE,
        "This app doesn't change Windows drivers, DJI device settings or Windows audio settings."
    )
}

// ---------------------------------------------------------------------------
// ログ
// ---------------------------------------------------------------------------

/// ログの重大度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// 通常の情報。
    Info,
    /// 警告（Listen-Guard 未確認、状態不明など）。
    Warning,
}

impl LogLevel {
    /// 表示用の短いタグ。
    pub fn tag(self) -> &'static str {
        match self {
            Self::Info => tr!("情報", "Info"),
            Self::Warning => tr!("警告", "Warning"),
        }
    }
}

/// ダッシュボードに表示する 1 件のログ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// 発生時刻（アプリ起動からの経過ミリ秒）。
    pub timestamp_ms: u64,
    /// 重大度。
    pub level: LogLevel,
    /// メッセージ本文。
    pub message: String,
}

impl LogEntry {
    /// 情報ログを作る。
    pub fn info(timestamp_ms: u64, message: impl Into<String>) -> Self {
        Self {
            timestamp_ms,
            level: LogLevel::Info,
            message: message.into(),
        }
    }

    /// 警告ログを作る。
    pub fn warning(timestamp_ms: u64, message: impl Into<String>) -> Self {
        Self {
            timestamp_ms,
            level: LogLevel::Warning,
            message: message.into(),
        }
    }

    /// 1 行の表示文字列。
    pub fn format_line(&self) -> String {
        let total_s = self.timestamp_ms / 1000;
        let ms = self.timestamp_ms % 1000;
        format!(
            "[{:>4}:{:03}] [{}] {}",
            total_s,
            ms,
            self.level.tag(),
            self.message
        )
    }
}

/// 固定容量のログリングバッファ。
#[derive(Debug, Clone)]
pub struct LogRing {
    entries: VecDeque<LogEntry>,
    capacity: usize,
    /// これまでに追加した件数（捨てた分も数える）。
    pushed: u64,
}

impl Default for LogRing {
    fn default() -> Self {
        Self::new(LOG_RING_CAPACITY)
    }
}

impl LogRing {
    /// 指定容量（0 は 1 に切り上げ）で作る。
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
            pushed: 0,
        }
    }

    /// 追加する。容量を超えたら最も古いものを捨てる。
    pub fn push(&mut self, entry: LogEntry) {
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
        self.pushed = self.pushed.wrapping_add(1);
    }

    /// 追加のたびに変わる番号。内容を比べずに「ログが増えたか」を判定できる
    /// （容量いっぱいで件数が変わらないときも変わる）。
    pub fn revision(&self) -> u64 {
        self.pushed
    }

    /// 古いものから順に参照する。
    pub fn iter(&self) -> impl Iterator<Item = &LogEntry> {
        self.entries.iter()
    }

    /// 古いものから順の `Vec` を返す。
    pub fn to_vec(&self) -> Vec<LogEntry> {
        self.entries.iter().cloned().collect()
    }

    /// 現在の件数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 空かどうか。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 容量。
    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

// ---------------------------------------------------------------------------
// 基本列挙
// ---------------------------------------------------------------------------

/// ダッシュボードの表示モード。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagnosticMode {
    /// 通常のダッシュボード表示。
    #[default]
    Normal,
    /// 検出方法と動作確認（読み取り専用の診断画面）。
    Diagnostics,
}

impl DiagnosticMode {
    /// 表示ラベル。
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => tr!("通常表示", "Standard view"),
            Self::Diagnostics => tr!(
                "動作確認・診断（読み取り専用）",
                "Checks and diagnostics (read-only)"
            ),
        }
    }
}

/// 受信機の種類区分（VID/PID からの判定。機種名の確定とは別）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RxKind {
    /// 標準 RX（2CA3:4015、Mic Mini 2S で実機確認）。
    Standard,
    /// モバイル RX（2CA3:4011, MI_06）。
    Mobile,
    /// DJI の Consumer Control 互換に基づく受信機。実機動作は未検証。
    CompatibleDji,
    /// 判定できない / 未確認。
    #[default]
    Unknown,
}

impl RxKind {
    /// インスタンス ID から区分する。判定できない場合は `Unknown`。
    pub fn from_instance_id(instance_id: &str) -> Self {
        use smb_core::{parse_device_id, RxKind as UsbKind};
        match parse_device_id(instance_id).filter(|device| device.is_dji()) {
            Some(device) => match device.kind() {
                UsbKind::StandardRx4015 => Self::Standard,
                UsbKind::MobileRx4011 => Self::Mobile,
                _ => Self::CompatibleDji,
            },
            None => Self::Unknown,
        }
    }

    /// 表示ラベル。
    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => tr!(
                "標準RX (Mic Mini 2S、2CA3:4015、実機確認済み)",
                "Standard receiver (Mic Mini 2S, 2CA3:4015, verified on hardware)"
            ),
            Self::Mobile => tr!(
                "モバイルRX (Mic Mini 2S、2CA3:4011、実機確認済み)",
                "Mobile receiver (Mic Mini 2S, 2CA3:4011, verified on hardware)"
            ),
            Self::CompatibleDji => tr!(
                "DJI 互換レシーバー (HID、実機未検証)",
                "DJI-compatible receiver (HID, not tested on hardware)"
            ),
            Self::Unknown => tr!("RX種別: 未確認", "Receiver type: unverified"),
        }
    }
}

// ---------------------------------------------------------------------------
// RX ビュー
// ---------------------------------------------------------------------------

/// 受信機（RX）の表示状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverView {
    /// RX の種類区分。
    pub kind: RxKind,
    /// 機種ラベル（例: "DJI Mic Mini 2S"）。未確認なら "未確認"。
    pub model_label: String,
    /// 接続しているか。
    pub connected: bool,
    /// 接続状態の説明（シリアルは末尾マスク）。
    pub connection_text: String,
    /// 認識された TX 数（0..=2）。
    pub recognized_tx_count: u8,
    /// 認識 TX 数の表示文字列。
    pub recognized_tx_text: String,
}

impl ReceiverView {
    /// 1 行の要約。
    pub fn summary_line(&self) -> String {
        trf!(
            "RX: {} / 機種: {} / {} / {}",
            "Receiver: {} / Model: {} / {} / {}",
            self.kind.label(),
            self.model_label,
            self.connection_text,
            self.recognized_tx_text
        )
    }
}

// ---------------------------------------------------------------------------
// 音声経路バナー
// ---------------------------------------------------------------------------

/// 音声経路の現在状態（受信機テレメトリ）。操作モードとは別物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPathBanner {
    /// テレメトリの値。未取得・未確認は [`AudioRoutingStatus::Unverified`]。
    pub status: AudioRoutingStatus,
    /// 実際にテレメトリを受信して得た値かどうか。
    pub observed: bool,
}

impl Default for AudioPathBanner {
    fn default() -> Self {
        Self {
            status: AudioRoutingStatus::Unverified,
            observed: false,
        }
    }
}

impl AudioPathBanner {
    /// バナーの見出し。未確認のときは「分離未確認」と明示する。
    pub fn headline(&self) -> &'static str {
        if !self.observed {
            return tr!(
                "音声経路: 分離未確認（RX の音声経路情報を受信していません）",
                "Audio path: separation unverified (no audio path information received from the receiver)"
            );
        }
        match self.status {
            AudioRoutingStatus::MonoMixed => tr!(
                "音声経路: 音声はRXで混合 (Mono)",
                "Audio path: mixed in the receiver (mono)"
            ),
            AudioRoutingStatus::StereoIndependent => {
                tr!(
                    "音声経路: 独立ステレオ（TX1/TX2 は分離したチャンネル）",
                    "Audio path: independent stereo (TX1 and TX2 on separate channels)"
                )
            }
            AudioRoutingStatus::SafetyTrackMixed => tr!(
                "音声経路: Safety Track 混合",
                "Audio path: Safety Track mixed in"
            ),
            AudioRoutingStatus::Unverified => {
                tr!("音声経路: 分離未確認", "Audio path: separation unverified")
            }
        }
    }

    /// 補足説明。
    pub fn detail(&self) -> &'static str {
        if !self.observed {
            return tr!(
                "受信機から音声経路の情報が届いていません。分離済みとは表示しません。",
                "No audio path info from the receiver yet, so the mics aren't shown as separated."
            );
        }
        match self.status {
            AudioRoutingStatus::MonoMixed => tr!(
                "受信機が TX1/TX2 をモノラルに混合して出力しています。",
                "The receiver is mixing TX1 and TX2 into a mono output."
            ),
            AudioRoutingStatus::StereoIndependent => {
                tr!(
                    "受信機は独立チャンネル出力の設定です（実際の分離は録音側で確認してください）。",
                    "The receiver is set to output separate channels (verify the separation in your recording app)."
                )
            }
            AudioRoutingStatus::SafetyTrackMixed => {
                tr!(
                    "Safety Track を混合して出力しています。",
                    "The output has the Safety Track mixed in."
                )
            }
            AudioRoutingStatus::Unverified => tr!(
                "受信機の音声経路を確認できていません。",
                "Couldn't confirm the audio path from the receiver."
            ),
        }
    }

    /// 未確認状態か。
    pub fn is_unverified(&self) -> bool {
        !self.observed || self.status == AudioRoutingStatus::Unverified
    }
}

// ---------------------------------------------------------------------------
// TX カード
// ---------------------------------------------------------------------------

/// 個体認識の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityBadge {
    /// 14 バイトのハードウェアシリアルで確認済み（末尾のみ表示）。
    SerialVerified {
        /// 末尾マスク済みのシリアル表示。
        masked_serial: String,
    },
    /// 手動登録で確認済み。
    ManualVerified {
        /// 手動登録のラベル。
        label: String,
    },
    /// 受信機単位で下ボタンを使う（TX 個体は特定しない）。名前は設定ファイルの
    /// 項目名に合わせたもので、許可の手順はもう無い。
    ReceiverConsent,
    /// 帰属が曖昧なためロック中。
    Ambiguous {
        /// 理由。
        reason: String,
    },
    /// 未確認。
    Unknown {
        /// 理由。
        reason: String,
    },
    /// 未接続。
    NotConnected,
}

impl IdentityBadge {
    /// 表示ラベル。
    pub fn label(&self) -> String {
        match self {
            Self::SerialVerified { masked_serial } => {
                trf!(
                    "シリアル確認済み（14B・末尾マスク）: {masked_serial}",
                    "Verified by serial (14 bytes, masked): {masked_serial}"
                )
            }
            Self::ManualVerified { label } => trf!(
                "手動登録で確認済み: {label}",
                "Verified by manual registration: {label}"
            ),
            Self::ReceiverConsent => tr!(
                "この受信機の下ボタン（つながっているマイクすべてが対象）",
                "The lower button of this receiver (applies to every connected mic)"
            )
            .to_string(),
            Self::Ambiguous { reason } => {
                trf!("曖昧ロック中: {reason}", "Locked (ambiguous): {reason}")
            }
            Self::Unknown { reason } => trf!("未確認: {reason}", "Unverified: {reason}"),
            Self::NotConnected => tr!("未接続", "Not connected").to_string(),
        }
    }

    /// 個体が確認済みか。
    pub fn is_verified(&self) -> bool {
        matches!(
            self,
            Self::SerialVerified { .. } | Self::ManualVerified { .. } | Self::ReceiverConsent
        )
    }

    /// 接続しているか。
    pub fn is_connected(&self) -> bool {
        !matches!(self, Self::NotConnected)
    }
}

/// 電池状態（受信機が報告した場合のみ）。
///
/// ゲージの生値は **向きが実機で未確認**（プロトコルメモでは「大きいほど減っている」
/// 可能性がある）。そのため残量 % にも「7 段階中いくつ残っている」にも換算せず、
/// 生値のまま・未確認と明記して表示する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryView {
    /// 受信機が報告した 3 ビットのゲージ生値（1..=7）。報告が 0 のときは `None`。
    pub gauge_raw: Option<u8>,
    /// 充電中か。
    pub charging: bool,
}

impl BatteryView {
    /// テレメトリから作る。
    pub fn from_telemetry(telemetry: &TxTelemetry) -> Self {
        Self {
            gauge_raw: telemetry.battery_gauge_raw,
            charging: telemetry.charging,
        }
    }

    /// 短い表示（カード用）。残量としては読めない値なので段階表示にしない。
    pub fn short_label(&self) -> String {
        match (self.charging, self.gauge_raw) {
            (true, _) => tr!("充電中", "Charging").to_string(),
            (false, Some(raw)) => trf!("電池 生値{raw}", "Battery raw value {raw}"),
            (false, None) => tr!("電池 情報なし", "No battery data").to_string(),
        }
    }

    /// 表示文字列。生値であり、残量としては未確認であることを明記する。
    pub fn text(&self) -> String {
        let charge = if self.charging {
            tr!("充電中", "charging")
        } else {
            tr!("充電なし", "not charging")
        };
        match self.gauge_raw {
            Some(raw) => trf!(
                "電池: {charge} / ゲージ生値 {raw}（1〜7。向きが未確認のため残量としては表示しません）",
                "Battery: {charge} / raw gauge value {raw} (1-7; its direction is unverified, so it isn't shown as remaining charge)"
            ),
            None => trf!(
                "電池: {charge} / ゲージ生値なし",
                "Battery: {charge} / no raw gauge value"
            ),
        }
    }
}

/// レシーバ表示用のメタ情報。`runtime.rs` が受信した `ReceiverInfo` を運ぶ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverFacts {
    /// RX インスタンス ID。
    pub instance_id: String,
    /// 機種。
    pub model: ReceiverModel,
}

/// ダッシュボードの TX カード 1 台分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxCardView {
    /// スロット。
    pub slot: TxSlot,
    /// "TX1" / "TX2"。
    pub slot_label: String,
    /// ユーザー任意の名前（未設定なら既定名）。
    pub display_name: String,
    /// 名前がユーザー設定値か。
    pub display_name_is_user_set: bool,
    /// 個体認識の状態。
    pub identity: IdentityBadge,
    /// TX が観測されているか。
    pub connected: bool,
    /// 電池状態（取得できる場合のみ `Some`）。
    pub battery: Option<BatteryView>,
    /// 操作モード（PC 側のボタン解釈設定）。
    pub mode: TxMode,
    /// 操作モードの表示ラベル。
    pub mode_label: String,
    /// 「通常」「Skydive」の切替が可能か（個体確認済みのときのみ）。
    pub can_toggle_mode: bool,
    /// 「手動登録」が可能か。
    pub can_reconfirm_register: bool,
    /// 「解除」（手動登録の解除）が可能か。
    pub can_clear_binding: bool,
    /// 確認済み個体の TxId（未確認なら `None`）。
    pub tx_id: Option<TxId>,
}

impl TxCardView {
    /// カードの要約行。
    pub fn summary_line(&self) -> String {
        let battery = match &self.battery {
            Some(b) => b.text(),
            None => tr!("電池: 未取得", "Battery: not available").to_string(),
        };
        trf!(
            "{}「{}」 / {} / {} / {} / 操作モード: {}",
            "{} \"{}\" / {} / {} / {} / Control mode: {}",
            self.slot_label,
            self.display_name,
            self.identity.label(),
            if self.connected {
                tr!("接続", "Connected")
            } else {
                tr!("未接続", "Not connected")
            },
            battery,
            self.mode_label
        )
    }
}

/// シリアル末尾 4 文字だけのマスク表示。
pub fn mask_serial_tail(serial: &str) -> String {
    let chars: Vec<char> = serial.chars().collect();
    if chars.len() <= 4 {
        return trf!("****（{}文字）", "**** ({} characters)", chars.len());
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    trf!("…{tail}（{}文字）", "…{tail} ({} characters)", chars.len())
}

/// スロットの短いラベル。
pub const fn tx_slot_label(slot: TxSlot) -> &'static str {
    match slot {
        TxSlot::Tx1 => "TX1",
        TxSlot::Tx2 => "TX2",
    }
}

/// ユーザー名未設定時の既定名。
pub fn default_tx_name(slot: TxSlot) -> &'static str {
    match slot {
        TxSlot::Tx1 => tr!("マイク 1", "Mic 1"),
        TxSlot::Tx2 => tr!("マイク 2", "Mic 2"),
    }
}

/// 操作モードの日本語ラベル。
pub fn tx_mode_label(mode: TxMode) -> &'static str {
    match mode {
        TxMode::Normal => tr!("通常 (Normal)", "Normal"),
        TxMode::Skydive => "Skydive",
    }
}

/// スロット一覧（TX1, TX2）。
pub const TX_SLOTS: [TxSlot; 2] = [TxSlot::Tx1, TxSlot::Tx2];

// ---------------------------------------------------------------------------
// Skydive 状態
// ---------------------------------------------------------------------------

/// Skydive の聞き取り状態の日本語ラベル。
pub fn skydive_state_label(state: SkydiveState) -> &'static str {
    match state {
        SkydiveState::NotRunning => tr!("未起動 (NotRunning)", "Not running"),
        SkydiveState::IdleNotListening => tr!(
            "待機中・未聞き取り (IdleNotListening)",
            "Idle, not listening"
        ),
        SkydiveState::Listening => tr!("聞き取り中 (Listening)", "Listening"),
        SkydiveState::TaskRunning => tr!("タスク実行中 (TaskRunning)", "Task running"),
        SkydiveState::Unknown => tr!("状態不明 (Unknown)", "Unknown"),
    }
}

/// 直近の Skydive 操作結果（`IntentRecord` の表示用コピー）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionResultView {
    /// 操作名（"start_listening" など）。
    pub action: &'static str,
    /// 操作前の状態。
    pub state_before: SkydiveState,
    /// Dry-Run だったか。
    pub dry_run: bool,
    /// ショートカット送信を伴ったか。
    pub shortcut: Option<String>,
    /// Skydive のプロセスが無く、アプリの起動を伴ったか（起動したアプリの ID）。
    pub app_launch: Option<String>,
    /// 結果。
    pub result: TargetResult,
    /// 記録時刻（アプリ起動からの経過ミリ秒）。
    pub timestamp_ms: u64,
}

impl ActionResultView {
    /// 表示文字列。
    pub fn summary(&self) -> String {
        let outcome = match &self.result {
            TargetResult::Confirmed => tr!("確認済み", "Confirmed").to_string(),
            TargetResult::Unconfirmed(detail) => trf!("未確認: {detail}", "Unconfirmed: {detail}"),
            TargetResult::Rejected(detail) => trf!("拒否: {detail}", "Rejected: {detail}"),
        };
        let mode = if self.dry_run {
            tr!("Dry-Run（実操作なし）", "Dry run (no real action)")
        } else {
            "Live"
        };
        // 起動の方式が分かるように、アプリの起動とショートカットを別々に出す
        //（両方あるときは、アプリを起動したあとにショートカットを送っている）。
        let app = match &self.app_launch {
            Some(id) => trf!(" / アプリ起動: {id}", " / app launch: {id}"),
            None => String::new(),
        };
        let shortcut = match &self.shortcut {
            Some(name) => trf!(" / ショートカット: {name}", " / shortcut: {name}"),
            None => String::new(),
        };
        trf!(
            "直近の操作: {}（操作前: {}{}{}） → {} [{}]",
            "Last action: {} (before: {}{}{}) → {} [{}]",
            self.action,
            self.state_before,
            app,
            shortcut,
            outcome,
            mode
        )
    }
}

/// Skydive の聞き取り状態と直近操作結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkydiveStatusView {
    /// 判定された状態。
    pub state: SkydiveState,
    /// 状態の表示ラベル。
    pub state_label: String,
    /// 判定の理由。
    pub reason: String,
    /// 判定の根拠（UI Automation の要素名など）。
    pub evidence: Vec<String>,
    /// 直近の操作結果。
    pub last_result: Option<ActionResultView>,
    /// 起動ショートカットの設定状態（未設定なら `None`）。
    pub launch_shortcut: Option<String>,
}

impl SkydiveStatusView {
    /// 1 行の要約。
    pub fn summary_line(&self) -> String {
        let last = match &self.last_result {
            Some(result) => result.summary(),
            None => tr!("直近の操作: なし", "Last action: none").to_string(),
        };
        trf!(
            "Skydive: {} / 理由: {} / {last}",
            "Skydive: {} / Reason: {} / {last}",
            self.state_label,
            self.reason
        )
    }
}

/// Skydive 操作ヘルパー（`skydive-dot-mic-bridge.exe --skydive-helper` として昇格起動される極小の裏方モード）の表示用の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkydiveHelperState {
    /// 未接続（ローカル読み取りのみ。Skydive の操作は行わない）。
    Disconnected,
    /// 管理者確認・接続待ち。
    Starting,
    /// 接続中（昇格ヘルパーが Skydive の操作を行う）。
    Connected,
    /// エラー。
    Error,
}

impl SkydiveHelperState {
    /// 画面・DTO 用の識別子。
    pub fn key(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Starting => "starting",
            Self::Connected => "connected",
            Self::Error => "error",
        }
    }

    /// 日本語ラベル。
    pub fn label_ja(self) -> &'static str {
        match self {
            Self::Disconnected => tr!("未接続", "Not connected"),
            Self::Starting => tr!("確認中", "Checking"),
            Self::Connected => tr!("接続中", "Connected"),
            Self::Error => tr!("エラー", "Error"),
        }
    }
}

/// Skydive 操作ヘルパーの状態（画面表示・DTO 用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkydiveHelperView {
    /// 状態。
    pub state: SkydiveHelperState,
    /// 接続中のヘルパー PID（接続中のみ）。
    pub pid: Option<u32>,
    /// 日本語の詳細（未接続時は直近の有効化結果の案内を含む）。
    pub detail_ja: String,
}

impl Default for SkydiveHelperView {
    fn default() -> Self {
        Self::disconnected()
    }
}

impl SkydiveHelperView {
    /// 未接続。
    pub fn disconnected() -> Self {
        Self {
            state: SkydiveHelperState::Disconnected,
            pid: None,
            detail_ja: tr!(
                "未接続です。状態の表示のみで、Skydive は操作しません。",
                "Not connected. The state is shown, but Skydive isn't controlled."
            )
            .to_string(),
        }
    }

    /// 管理者確認・接続待ち。
    pub fn starting() -> Self {
        Self {
            state: SkydiveHelperState::Starting,
            pid: None,
            detail_ja: tr!(
                "UAC の承認とヘルパーの接続を待っています…",
                "Waiting for UAC approval and the helper…"
            )
            .to_string(),
        }
    }

    /// 接続中。
    pub fn connected(pid: u32) -> Self {
        Self {
            state: SkydiveHelperState::Connected,
            pid: Some(pid),
            detail_ja: trf!(
                "接続中（PID {pid}）。Skydive の操作（マイク開始/停止・タスク停止）はこのヘルパーが行います。",
                "Connected (PID {pid}). This helper controls Skydive (starting and stopping the mic, stopping the task)."
            ),
        }
    }

    /// エラー。
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            state: SkydiveHelperState::Error,
            pid: None,
            detail_ja: message.into(),
        }
    }

    /// バックエンドのヘルパー状態から表示用の状態を作る。
    pub fn from_status(status: &HelperStatus) -> Self {
        match status {
            HelperStatus::Disconnected => Self::disconnected(),
            HelperStatus::Starting => Self::starting(),
            HelperStatus::Connected { pid } => Self::connected(*pid),
            HelperStatus::Error(message) => Self::error(message.clone()),
        }
    }

    /// 未接続のときだけ、直近の有効化結果などの詳細で上書きする。
    pub fn with_detail(mut self, detail: Option<&str>) -> Self {
        if self.state == SkydiveHelperState::Disconnected {
            if let Some(detail) = detail {
                self.detail_ja = detail.to_string();
            }
        }
        self
    }

    /// 接続中か。
    pub fn is_connected(&self) -> bool {
        self.state == SkydiveHelperState::Connected
    }

    /// 「Skydive に接続…」を押せる状態か（確認中・接続中は押せない）。
    pub fn can_enable(&self) -> bool {
        !matches!(
            self.state,
            SkydiveHelperState::Starting | SkydiveHelperState::Connected
        )
    }

    /// 1 行の要約。
    pub fn summary_line(&self) -> String {
        match self.pid {
            Some(pid) => trf!(
                "Skydive 操作ヘルパー: {}（PID {pid}）— {}",
                "Skydive control helper: {} (PID {pid}) — {}",
                self.state.label_ja(),
                self.detail_ja
            ),
            None => trf!(
                "Skydive 操作ヘルパー: {} — {}",
                "Skydive control helper: {} — {}",
                self.state.label_ja(),
                self.detail_ja
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Listen-Guard 警告
// ---------------------------------------------------------------------------

/// Listen-Guard の警告（聞き取り停止を確認できなかった）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardWarningView {
    /// 発生トリガー。
    pub trigger: GuardTrigger,
    /// 対象名（例 "Skydive"）。
    pub target: String,
    /// 詳細。
    pub detail: String,
    /// 発生時刻。
    pub at_ms: u64,
    /// 現在も警告中か（確認済みで解消したら `false`）。
    pub active: bool,
}

/// Guard トリガーの日本語ラベル。
pub fn guard_trigger_label(trigger: GuardTrigger) -> &'static str {
    match trigger {
        GuardTrigger::RxDisconnected => tr!("RX 切断", "receiver disconnected"),
        GuardTrigger::TxDisconnected => tr!("TX 切断", "mic disconnected"),
        GuardTrigger::SystemResume => tr!("スリープ復帰", "resume from sleep"),
        GuardTrigger::AppExit => tr!("アプリ終了", "app exit"),
        GuardTrigger::MasterDisabled => tr!("マスター無効", "master switch off"),
        GuardTrigger::ModeChanged => tr!("モード変更", "mode change"),
        GuardTrigger::StateSync => tr!("状態同期", "state sync"),
        GuardTrigger::MaxDurationReached => tr!("上限時間", "listening time limit"),
        GuardTrigger::AttributionChanged => {
            tr!("マイク構成の変化", "change in which mics are seen")
        }
    }
}

impl GuardWarningView {
    /// 警告バナーの見出し。
    pub fn title(&self) -> String {
        trf!(
            "Listen-Guard 警告（{}）",
            "Listen-Guard warning ({})",
            guard_trigger_label(self.trigger)
        )
    }

    /// 警告バナーの本文。
    pub fn body(&self) -> String {
        trf!(
            "聞き取り停止を確認できませんでした（対象: {} / {}）。Windows のマイクミュートや代用ショートカットは使わず、Skydive の画面上で状態を確認してください。",
            "Couldn't confirm that listening stopped (target: {} / {}). Check the state in the Skydive window instead of using the Windows mic mute or a substitute shortcut.",
            self.target,
            self.detail
        )
    }
}

// ---------------------------------------------------------------------------
// 検出方法
// ---------------------------------------------------------------------------

/// 検出方法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionMethod {
    /// HID（Raw Input / HID ボタン）。
    Hid,
    /// WinUSB パッシブ Bulk 監視（読み取り専用）。
    WinUsbPassiveBulk,
}

impl DetectionMethod {
    /// 表示ラベル。
    pub fn label(self) -> &'static str {
        match self {
            Self::Hid => "HID",
            Self::WinUsbPassiveBulk => tr!("WinUSB パッシブ Bulk", "WinUSB passive bulk"),
        }
    }
}

/// 検出方法の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetectionState {
    /// 利用可能（バインド済み / 検出済み）。
    Ready,
    /// 未バインド（ドライバー未導入。ドライバーは変更しない）。
    NotBound,
    /// デバイス未検出。
    NotPresent,
    /// 未確認。
    #[default]
    Unverified,
    /// 確認そのものが失敗。
    Error,
}

impl DetectionState {
    /// 表示ラベル。
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => tr!("利用可能", "Available"),
            Self::NotBound => tr!(
                "未バインド（ドライバー未導入）",
                "Not bound (driver not installed)"
            ),
            Self::NotPresent => tr!("未検出", "Not detected"),
            Self::Unverified => tr!("未確認", "Unverified"),
            Self::Error => tr!("確認エラー", "Check failed"),
        }
    }
}

/// 検出方法 1 つ分の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionMethodStatus {
    /// 検出方法。
    pub method: DetectionMethod,
    /// 状態。
    pub state: DetectionState,
    /// 詳細（読み取り専用で確認した内容）。
    pub detail: String,
}

impl DetectionMethodStatus {
    /// 1 行の表示文字列。
    pub fn line(&self) -> String {
        trf!(
            "検出方法 {}: {} — {}",
            "Detection method {}: {} — {}",
            self.method.label(),
            self.state.label(),
            self.detail
        )
    }
}

/// 検出方法（HID / WinUSB パッシブ Bulk）の状態表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionStatusView {
    /// HID の状態。
    pub hid: DetectionMethodStatus,
    /// WinUSB パッシブ Bulk の状態。
    pub bulk: DetectionMethodStatus,
}

impl Default for DetectionStatusView {
    fn default() -> Self {
        Self {
            hid: DetectionMethodStatus {
                method: DetectionMethod::Hid,
                state: DetectionState::Unverified,
                detail: tr!("まだ確認していません", "Not checked yet").to_string(),
            },
            bulk: DetectionMethodStatus {
                method: DetectionMethod::WinUsbPassiveBulk,
                state: DetectionState::Unverified,
                detail: tr!("まだ確認していません", "Not checked yet").to_string(),
            },
        }
    }
}

impl DetectionStatusView {
    /// 2 行の表示文字列。
    pub fn lines(&self) -> Vec<String> {
        vec![self.hid.line(), self.bulk.line()]
    }

    /// 1 行の要約。
    pub fn summary_line(&self) -> String {
        trf!(
            "検出方法: HID={} / WinUSB パッシブ Bulk={}",
            "Detection methods: HID={} / WinUSB passive bulk={}",
            self.hid.state.label(),
            self.bulk.state.label()
        )
    }
}

// ---------------------------------------------------------------------------
// 設定表示
// ---------------------------------------------------------------------------

/// 下ボタンの音量アップ抑止は設定ではなく自動（下ボタンで Skydive を操作できる間だけ）。
pub const VOLUME_UP_SUPPRESSION_LINE: &str =
    "下ボタンの音量アップを防ぐ: 自動（下ボタンで Skydive を操作できる間だけ）";

/// [`VOLUME_UP_SUPPRESSION_LINE`] を表示言語で返す。
pub fn volume_up_suppression_line() -> &'static str {
    tr!(
        VOLUME_UP_SUPPRESSION_LINE,
        "Block volume up from the lower button: automatic (only while the lower button can control Skydive)"
    )
}

/// 設定項目の表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsView {
    /// Skydive 起動ショートカットの生の設定値（未設定・空白なら `None`）。
    pub skydive_launch_shortcut: Option<String>,
    /// 二連続押下判定窓（ms）。
    pub double_tap_window_ms: u16,
    /// 下部リンクボタンの二連続押下を実機で確認済みと設定しているか。
    pub double_press_verified: bool,
    /// スマート1回押し（タスク実行中→停止）が ON か（既定 ON）。
    pub smart_single_press: bool,
    /// 自動起動が ON か（レジストリの実状態。初期 OFF）。
    pub autostart_enabled: bool,
    /// 設定ファイルのパス文字列。
    pub config_path: String,
}

impl SettingsView {
    /// 起動ショートカットの表示文字列。未設定は勝手に既定値を作らない。
    pub fn shortcut_text(&self) -> String {
        match &self.skydive_launch_shortcut {
            None => tr!(
                "未設定（起動ショートカットなし。NotRunning 時は起動しません）",
                "Not set (no launch shortcut; Skydive won't be launched when it isn't running)"
            )
            .to_string(),
            Some(raw) => match smb_skydive::ShortcutSpec::parse(raw) {
                Ok(spec) => spec.canonical_string(),
                Err(_) => trf!(
                    "設定不正（無効な値）: {raw}",
                    "Invalid setting (not a valid value): {raw}"
                ),
            },
        }
    }

    /// 二連続押下判定窓の表示文字列。
    pub fn double_tap_text(&self) -> String {
        trf!(
            "二連続押下判定窓: {} ms / 二連続押下: {}",
            "Double-press window: {} ms / Double press: {}",
            self.double_tap_window_ms,
            if self.double_press_verified {
                tr!("実機確認済み（有効）", "verified on hardware (enabled)")
            } else {
                tr!(
                    "未確認（短押しのみ発火）",
                    "unverified (only a short press fires)"
                )
            }
        )
    }

    /// 1回押しで起動と開始トグルボタンの表示文字列。
    pub fn smart_single_press_text(&self) -> String {
        trf!(
            "作業中の1回押しで停止: {}",
            "Press once to stop a task: {}",
            if self.smart_single_press { "ON" } else { "OFF" }
        )
    }

    /// 自動起動の表示文字列。
    pub fn autostart_text(&self) -> String {
        if self.autostart_enabled {
            tr!(
                "自動起動: ON（HKCU\\...\\Run に登録済み）",
                "Start with Windows: ON (registered under HKCU\\...\\Run)"
            )
            .to_string()
        } else {
            tr!(
                "自動起動: OFF（初期設定）",
                "Start with Windows: OFF (default)"
            )
            .to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// Capability 表示
// ---------------------------------------------------------------------------

/// 機能ごとの確認状態（1 行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityLine {
    /// 機能。
    pub capability: Capability,
    /// 日本語名。
    pub label: String,
    /// 三値の確認状態。
    pub state: SupportState,
    /// 日本語の状態ラベル。
    pub state_label: String,
}

/// Capability の日本語名。
pub fn capability_japanese_label(capability: Capability) -> &'static str {
    match capability {
        Capability::TxUniqueId => tr!("TX 個体 ID（シリアル）", "Mic unit ID (serial)"),
        Capability::PerTxAttribution => tr!("TX 個体の帰属特定", "Per-mic attribution"),
        Capability::LowerShortPress => tr!("下ボタン: 短押し", "Lower button: short press"),
        Capability::LowerDoublePress => tr!("下ボタン: 二連続押下", "Lower button: double press"),
        Capability::LowerLongPress => tr!("下ボタン: 長押し", "Lower button: long press"),
        Capability::BatteryTelemetry => tr!("電池テレメトリ", "Battery telemetry"),
        Capability::AudioModeTelemetry => tr!("音声モードテレメトリ", "Audio mode telemetry"),
    }
}

/// 三値状態の日本語ラベル。未確認を「動作済み」と読ませない。
pub fn support_state_label(state: SupportState) -> &'static str {
    match state {
        SupportState::Verified => tr!("確認済み", "Verified"),
        SupportState::Unsupported => tr!("未対応（確認済み）", "Not supported (verified)"),
        SupportState::Unverified => tr!("未確認", "Unverified"),
    }
}

/// CapabilityMatrix を表示用の行に変換する。
pub fn capability_lines(matrix: &CapabilityMatrix) -> Vec<CapabilityLine> {
    Capability::ALL
        .iter()
        .map(|&capability| {
            let state = matrix.get(capability);
            CapabilityLine {
                capability,
                label: capability_japanese_label(capability).to_string(),
                state,
                state_label: support_state_label(state).to_string(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// スナップショット
// ---------------------------------------------------------------------------

/// ゼロドライバー HID 単体運用時にユーザーが明示登録した RX 単位の手動バインド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxManualBindingFacts {
    /// 対象の受信機インスタンス ID。
    pub rx_instance_id: String,
    /// 画面に表示するラベル（RX のインスタンス ID を含まない人間向けの名前）。
    pub label: String,
    /// エンジンが発行した帰属 ID。
    pub tx_id: TxId,
}

/// スナップショット構築の材料（`runtime.rs` が収集する）。
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotFacts {
    /// Read-only status shown on the home tab.
    pub home: HomeStatus,
    /// Native selector presentation, independent of the WebView.
    pub selector: SelectorView,
    /// 現在の設定。
    pub config: AppConfig,
    /// Dry-Run モードか。
    pub dry_run: bool,
    /// 表示モード。
    pub diagnostic_mode: DiagnosticMode,
    /// 接続中の受信機（未接続なら `None`）。
    pub receiver: Option<ReceiverFacts>,
    /// RX から受信した音声経路テレメトリ（未取得なら `None`）。
    pub audio_routing: Option<AudioRoutingStatus>,
    /// 現在の全観測。
    pub observations: Vec<TxObservation>,
    /// observations に対応する帰属結果。
    pub attributions: Vec<TxAttribution>,
    /// RX 単位の手動登録（ゼロドライバー HID 単体運用）。なければ `None`。
    pub rx_manual_binding: Option<RxManualBindingFacts>,
    /// TX 観測が 1 件もなく、RX が 1 台だけ接続しているため、
    /// TX1 カードから RX 単位の手動登録を申し込める状態か。
    pub rx_manual_registration_available: bool,
    /// Skydive の状態判定結果。
    pub skydive: StateReport,
    /// Skydive 操作ヘルパー（極小昇格ヘルパー）の状態。
    pub skydive_helper: SkydiveHelperView,
    /// 直近の操作結果。
    pub last_result: Option<ActionResultView>,
    /// 現在アクティブな Listen-Guard 警告。
    pub guard_warning: Option<GuardWarningView>,
    /// 検出方法の状態。
    pub detection: DetectionStatusView,
    /// 自動起動の実状態。
    pub autostart_enabled: bool,
    /// 設定ファイルのパス文字列。
    pub config_path: String,
    /// 機能確認マトリクス。
    pub capabilities: CapabilityMatrix,
    /// ログ（古い順）。
    pub log: Vec<LogEntry>,
    /// 現在時刻（アプリ起動からの経過ミリ秒）。
    pub now_ms: u64,
    /// 「いま下ボタンを押したらどうなるか」の材料（エンジンから読み取る）。
    pub control: ControlFacts,
}

/// Presence checks for devices and windows shown on the home tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HomeStatus {
    /// An active DJI capture endpoint was found by Windows.
    pub dji_capture_present: Option<bool>,
    /// A matching Dot window was found without opening or inspecting it.
    pub dots_window_present: Option<bool>,
}

/// Phase plus the worker's monotonic time origin for overlay animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SelectorView {
    /// Current overlay contents.
    pub phase: crate::selector::SelectorPhase,
    /// Start of the worker clock. None when this worker has no selector.
    pub epoch: Option<std::time::Instant>,
}

/// エンジンから読み取った「いま下ボタンを押したらどうなるか」の材料。
///
/// 既定値は「受信機なし・保留なし・テレメトリなし」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlFacts {
    /// 受信機側から見た、押下が実行できるかどうか。
    pub readiness: PressReadiness,
    /// 聞き取りの停止を要求したが確認できていないか（赤の警告）。
    pub stop_unconfirmed: bool,
    /// 直近のボタン押下に対するフィードバック（何もしなかった場合の理由を含む）。
    pub last_feedback: Option<PressFeedback>,
    /// アプリが始めた聞き取りが上限時間で自動停止されるまでの残り時間（ms）。
    pub listening_remaining_ms: Option<u64>,
    /// 接続中の受信機が報告した TX テレメトリ（Bulk 受信時のみ）。
    pub telemetry: Vec<TxTelemetry>,
}

impl Default for ControlFacts {
    fn default() -> Self {
        Self {
            readiness: PressReadiness::NoReceiver,
            stop_unconfirmed: false,
            last_feedback: None,
            listening_remaining_ms: None,
            telemetry: Vec::new(),
        }
    }
}

/// 接続中の受信機の「下ボタンで操作する」スイッチの表示用の状態。
///
/// 許可の手順は無い。受信機は最初から ON で、ユーザーが OFF にしたときだけ OFF。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonControlView {
    /// いま切り替えられるか（受信機が 1 台だけつながっていて、マイクごとの
    /// カードが出ていない。カードがあるときは、カードのスイッチで操作する）。
    pub available: bool,
    /// ON か。受信機がつながっていないときは、既定の ON を示す。
    pub enabled: bool,
}

impl Default for ButtonControlView {
    fn default() -> Self {
        Self {
            available: false,
            enabled: true,
        }
    }
}

/// PC 側の聞き取り上限時間の表示用の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ListeningLimitView {
    /// 上限（分）。`None` は無効。
    pub max_minutes: Option<u32>,
    /// アプリが始めた聞き取りが自動停止されるまでの残り時間（ms）。
    pub remaining_ms: Option<u64>,
}

impl ListeningLimitView {
    /// 設定の表示文字列。
    pub fn text(&self) -> String {
        match self.max_minutes {
            Some(minutes) => trf!(
                "聞き取りの上限時間: {minutes} 分（このアプリが始めた聞き取りだけを自動で止めます）",
                "Listening time limit: {minutes} min (only listening started by this app is stopped automatically)"
            ),
            None => tr!("聞き取りの上限時間: なし", "Listening time limit: none").to_string(),
        }
    }
}

/// What is known, when the screen is drawn, about what a press could do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressProspect {
    /// A press ends Skydive listening or stops its task (no picker).
    pub stops_skydive: bool,
    /// The ChatGPT window was not found missing.
    pub dots_startable: bool,
    /// Skydive is listening or otherwise using the microphone.
    pub mic_busy: bool,
}

/// The sentence under the headline: what the next press of the lower button
/// does, for what the button is set to control. `None` keeps the Skydive
/// sentence (the button controls Skydive only, a press would stop Skydive,
/// or a settings preview is showing).
///
/// It follows the same rules as [`crate::selector::Selector::press`], from
/// what the screen last knew. The press itself decides again from a fresh
/// reading.
pub fn selector_next_press(
    phase: crate::selector::SelectorPhase,
    settings: &smb_core::config::SelectorSettings,
    prospect: PressProspect,
) -> Option<String> {
    use crate::selector::SelectorPhase;
    use smb_core::config::ButtonTarget;
    Some(
        match phase {
            SelectorPhase::Selecting { preview: false, .. } => tr!(
                "選びたい方が光ったら、下ボタンをもう1回押してください",
                "Press the lower button again when your choice lights up"
            ),
            SelectorPhase::DotsOpening { undo: true, .. } => tr!(
                "ChatGPT で Dot を開いています。いま下ボタンを押すと取り消します",
                "Opening Dot in ChatGPT. Press the lower button now to cancel"
            ),
            SelectorPhase::DotsOpening { undo: false, .. } => tr!(
                "ChatGPT で Dot を開いています。開いたら音声入力を始めます",
                "Opening Dot in ChatGPT. Dictation starts once it is open"
            ),
            SelectorPhase::DotsStarting { undo: true, .. } => tr!(
                "いま下ボタンを押すと、送信せずに取り消します",
                "Press the lower button now to cancel without sending"
            ),
            SelectorPhase::DotsStarting { undo: false, .. } => tr!(
                "音声入力が始まるのを待っています",
                "Waiting for dictation to start"
            ),
            SelectorPhase::DotsListening { submit: true, .. } => tr!(
                "話し終えたら下ボタンを押すと、終了して送信します",
                "When you finish, press the lower button to send"
            ),
            SelectorPhase::DotsListening { submit: false, .. } => tr!(
                "話し終えたら下ボタンを押すと、終了します（送信しません）",
                "When you finish, press the lower button to stop (nothing is sent)"
            ),
            SelectorPhase::DotsCancelling { .. } => tr!(
                "音声入力を取り消しています（送信しません）",
                "Canceling dictation. Nothing will be sent"
            ),
            SelectorPhase::DotsPending { .. } => tr!(
                "送信できるようになるまで待っています",
                "Waiting until it can be sent"
            ),
            SelectorPhase::Idle | SelectorPhase::Notice { .. } => match settings.target {
                ButtonTarget::Skydive => return None,
                // The press goes to Skydive (it listens, works or holds the
                // microphone): the sentence is the one of a Skydive press.
                ButtonTarget::Both if prospect.stops_skydive || prospect.mic_busy => return None,
                ButtonTarget::Both => tr!(
                    "下ボタンを押すと、Skydive と Dot から選べます",
                    "Press the lower button to choose Skydive or Dot"
                ),
                ButtonTarget::Dots if prospect.mic_busy => tr!(
                    "Skydive がマイクを使っている間は、Dot を始めません",
                    "Dot can't start while Skydive is using the microphone"
                ),
                ButtonTarget::Dots if !prospect.dots_startable => tr!(
                    "ChatGPT アプリを開くと、下ボタンで Dot を始められます",
                    "Open the ChatGPT app to start Dot with the lower button"
                ),
                ButtonTarget::Dots => tr!(
                    "下ボタンを押すと Dot の音声入力を始めます",
                    "Press the lower button to start Dot dictation"
                ),
            },
            SelectorPhase::Selecting { preview: true, .. }
            | SelectorPhase::DotsSubmitted { .. } => return None,
        }
        .to_string(),
    )
}

/// Colour and headline while the button controls Dot only and nothing is in
/// progress. Skydive is not operated in that mode, so nothing about starting
/// or connecting Skydive is asked of the user here.
pub(crate) fn dots_only_headline(prospect: PressProspect) -> (BridgeVisualState, &'static str) {
    if prospect.mic_busy {
        (
            BridgeVisualState::Inactive,
            tr!(
                "Skydive がマイクを使っています",
                "Skydive is using the microphone"
            ),
        )
    } else if !prospect.dots_startable {
        (
            BridgeVisualState::NeedsAttention,
            tr!("ChatGPT が開いていません", "ChatGPT isn't open"),
        )
    } else {
        (BridgeVisualState::Ready, tr!("準備 OK", "Ready"))
    }
}

/// ダッシュボードに表示する全内容のスナップショット。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardSnapshot {
    /// Read-only status shown on the home tab.
    pub home: HomeStatus,
    /// State needed by the native overlay.
    pub selector: SelectorView,
    /// Current persisted selector settings.
    pub selector_settings: smb_core::config::SelectorSettings,
    /// Look and place of the on-screen prompt.
    pub overlay: smb_core::config::OverlaySettings,
    /// The stored display language preference.
    pub language: smb_core::i18n::LanguageSetting,
    /// エンジンのマスタースイッチ。このアプリでは常に有効（操作の ON/OFF は
    /// 「下ボタンで操作する」の 1 つだけで、画面にもトレイにも出さない）。
    pub master_enabled: bool,
    /// Dry-Run モードか。
    pub dry_run: bool,
    /// 表示モード。
    pub diagnostic_mode: DiagnosticMode,
    /// RX の状態。
    pub rx: ReceiverView,
    /// 音声経路バナー。
    pub audio_path: AudioPathBanner,
    /// TX1, TX2 のカード。
    pub tx_cards: [TxCardView; 2],
    /// Skydive の状態。
    pub skydive: SkydiveStatusView,
    /// Skydive 操作ヘルパーの状態。
    pub skydive_helper: SkydiveHelperView,
    /// UIPI 権限ブロック中で、Skydive 操作ヘルパーの有効化が必要か
    /// （UIPI ブロック中かつヘルパー未接続のときだけ `true`）。
    pub skydive_permission_required: bool,
    /// WASAPI 実測の Skydive マイク使用状態（未取得なら `None`）。
    pub skydive_mic_active: Option<bool>,
    /// Listen-Guard 警告（アクティブなもの）。
    pub guard_warning: Option<GuardWarningView>,
    /// 検出方法の状態。
    pub detection: DetectionStatusView,
    /// 設定表示。
    pub settings: SettingsView,
    /// RX 単位の手動登録（ゼロドライバー HID 単体運用）。なければ `None`。
    pub rx_manual_binding: Option<RxManualBindingFacts>,
    /// TX 観測がなく単一 RX 接続のため、TX1 から手動登録を申し込める状態か。
    pub rx_manual_registration_available: bool,
    /// 機能確認の行。
    pub capabilities: Vec<CapabilityLine>,
    /// ログ（古い順）。
    pub log: Vec<LogEntry>,
    /// 現在時刻（アプリ起動からの経過ミリ秒）。
    pub now_ms: u64,
    /// 接続中の受信機の台数。
    pub rx_count: usize,
    /// 手動登録が自動解除された累計回数。
    pub binding_revocations: u64,
    /// ダッシュボードを前面へ戻す合図の累計回数（増えたときに 1 回だけ戻す。
    /// 画面の内容には出さない）。
    pub refocus_seq: u64,
    /// 下部リンクなどの実機ボタン入力を受けた累計回数（画面の反応表示用）。
    pub press_seq: u64,
    /// 直近の入力の帰属先。帰属できない・実行しなかった入力は `None`。
    pub press_tx: Option<TxId>,
    /// 6 色の統一状態と「いま下ボタンを押すとどうなるか」の一文。
    pub status: BridgeStatus,
    /// 直近のボタン押下に対するフィードバック（何もしなかった理由を含む）。
    pub last_feedback: Option<PressFeedback>,
    /// 接続中の受信機の「下ボタンで操作する」スイッチ。
    pub button_control: ButtonControlView,
    /// PC 側の聞き取り上限時間。
    pub listening_limit: ListeningLimitView,
}

impl DashboardSnapshot {
    /// Dry-Run の表示文字列。
    pub fn dry_run_text(&self) -> String {
        if self.dry_run {
            tr!(
                "Dry-Run: 有効（状態読み取りと意図ログのみ・実操作なし）",
                "Dry run: on (reads the state and logs intent only, no real action)"
            )
            .to_string()
        } else {
            tr!(
                "Dry-Run: 無効（Live・確認できた操作のみ実行）",
                "Dry run: off (live, only confirmed actions are performed)"
            )
            .to_string()
        }
    }

    /// トレイのツールチップ用の短い要約。
    pub fn tray_tooltip(&self) -> String {
        format!(
            "Skydive + Dot Mic Bridge — {}{} / Skydive: {}",
            if self.dry_run {
                tr!("Dry-Run / ", "Dry run / ")
            } else {
                ""
            },
            self.rx.connection_text,
            self.skydive.state_label
        )
    }

    /// WASAPI 実測の Skydive マイク使用状態の表示文字列。
    ///
    /// 画面上の「いま Skydive がマイクを使っています／使っていません」と
    /// 同じ文言を自己チェックの要約にも使う。
    pub fn skydive_mic_text(&self) -> String {
        match self.skydive_mic_active {
            Some(true) => tr!(
                "Skydive マイク使用状態（WASAPI 実測）: いま Skydive がマイクを使っています",
                "Skydive mic use (measured with WASAPI): Skydive is using the mic now"
            )
            .to_string(),
            Some(false) => tr!(
                "Skydive マイク使用状態（WASAPI 実測）: いま Skydive はマイクを使っていません",
                "Skydive mic use (measured with WASAPI): Skydive isn't using the mic now"
            )
            .to_string(),
            None => tr!(
                "Skydive マイク使用状態: 未確認（WASAPI 実測を取得できていません）",
                "Skydive mic use: unverified (no WASAPI measurement available)"
            )
            .to_string(),
        }
    }

    /// 自己チェックやテストで使う、全項目のテキスト要約。
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = vec![
            trf!("表示: {}", "View: {}", self.diagnostic_mode.label()),
            trf!(
                "状態: {}（{}）— {}",
                "Status: {} ({}) — {}",
                self.status.state.label_ja(),
                self.status.state.color_name(),
                self.status.headline_ja
            ),
            trf!(
                "いま下ボタンを押すと: {}",
                "Pressing the lower button now: {}",
                self.status.next_press_ja
            ),
            self.listening_limit.text(),
            self.dry_run_text(),
            self.rx.summary_line(),
            self.audio_path.headline().to_string(),
            audio_path_note().to_string(),
        ];
        for card in &self.tx_cards {
            lines.push(card.summary_line());
        }
        lines.push(self.skydive.summary_line());
        if let Some(result) = &self.skydive.last_result {
            lines.push(result.summary());
        }
        lines.push(self.skydive_helper.summary_line());
        lines.push(trf!(
            "Skydive 権限ブロック: {}",
            "Skydive permission block: {}",
            self.skydive_permission_required
        ));
        lines.push(self.skydive_mic_text());
        if let Some(warning) = &self.guard_warning {
            lines.push(warning.title());
            lines.push(warning.body());
        }
        lines.extend(self.detection.lines());
        lines.push(trf!(
            "起動ショートカット: {}",
            "Launch shortcut: {}",
            self.settings.shortcut_text()
        ));
        lines.push(self.settings.double_tap_text());
        lines.push(self.settings.smart_single_press_text());
        lines.push(volume_up_suppression_line().to_string());
        lines.push(self.settings.autostart_text());
        lines.push(trf!(
            "設定ファイル: {}",
            "Settings file: {}",
            self.settings.config_path
        ));
        for line in &self.capabilities {
            lines.push(trf!(
                "機能確認 {}: {}",
                "Capability {}: {}",
                line.label,
                line.state_label
            ));
        }
        lines
    }
}

fn build_tx_card(slot: TxSlot, facts: &SnapshotFacts) -> TxCardView {
    let base = TxCardView {
        slot,
        slot_label: tx_slot_label(slot).to_string(),
        display_name: default_tx_name(slot).to_string(),
        display_name_is_user_set: false,
        identity: IdentityBadge::NotConnected,
        connected: false,
        battery: None,
        mode: TxMode::Normal,
        mode_label: tx_mode_label(TxMode::Normal).to_string(),
        can_toggle_mode: false,
        can_reconfirm_register: false,
        can_clear_binding: false,
        tx_id: None,
    };

    // 接続中の RX に属する観測を探す。受信機が未接続なら未接続扱い。
    let Some(receiver) = &facts.receiver else {
        return base;
    };
    let observation_index = facts
        .observations
        .iter()
        .position(|obs| obs.slot == slot && obs.rx_instance_id == receiver.instance_id);
    let Some(index) = observation_index else {
        // ゼロドライバー HID 単体運用では、ユーザーが明示登録した RX 単位の
        // 手動バインドを TX1 カードとして表示する（TX2 には割り当てない）。
        // エンジンの帰属と同じ優先順位（手動登録 → 受信機単位）。
        if slot == TxSlot::Tx1 {
            if let Some(binding) = &facts.rx_manual_binding {
                if binding.rx_instance_id == receiver.instance_id {
                    let mut card = base;
                    card.connected = true;
                    apply_verified_tx(
                        &mut card,
                        facts,
                        &binding.tx_id,
                        IdentityBadge::ManualVerified {
                            label: binding.label.clone(),
                        },
                    );
                    return card;
                }
            }
            // TX 個体を観測していない受信機は、TX 個体を特定しないまま TX1 カードに
            // 「この受信機の下ボタン」として表示する。許可の手順は無く、受信機が
            // つながっていれば最初からこの扱いになる。
            if let Some(scope) = TxId::receiver_scope(&receiver.instance_id) {
                let mut card = base;
                card.connected = true;
                apply_verified_tx(&mut card, facts, &scope, IdentityBadge::ReceiverConsent);
                return card;
            }
        }
        return base;
    };

    let attribution = facts.attributions.get(index);
    let mut card = base;
    card.connected = true;
    // 電池などのテレメトリは個体認識と無関係に、同じスロットの報告をそのまま載せる。
    card.battery = facts
        .control
        .telemetry
        .iter()
        .find(|telemetry| telemetry.slot == slot)
        .map(BatteryView::from_telemetry);

    match attribution {
        Some(TxAttribution::Verified { tx_id, reason }) => {
            let identity = match tx_id {
                TxId::HardwareSerial(serial) => IdentityBadge::SerialVerified {
                    masked_serial: mask_serial_tail(serial),
                },
                TxId::ManualBinding(label) => IdentityBadge::ManualVerified {
                    label: label.clone(),
                },
                TxId::ReceiverScope(_) => IdentityBadge::ReceiverConsent,
            };
            apply_verified_tx(&mut card, facts, tx_id, identity);
            // reason は確認根拠としてそのまま表示に含めないが、ラベルは tx_id から作る。
            let _ = reason;
        }
        Some(TxAttribution::Ambiguous { reason }) => {
            card.identity = IdentityBadge::Ambiguous {
                reason: reason.clone(),
            };
            card.can_toggle_mode = false;
            card.can_reconfirm_register = true;
            card.can_clear_binding = true;
        }
        Some(TxAttribution::Unknown { reason }) => {
            card.identity = IdentityBadge::Unknown {
                reason: reason.clone(),
            };
            card.can_toggle_mode = false;
            card.can_reconfirm_register = true;
            card.can_clear_binding = true;
        }
        None => {
            card.identity = IdentityBadge::Unknown {
                reason: tr!("帰属結果がありません", "No attribution result").to_string(),
            };
            card.can_toggle_mode = false;
            card.can_reconfirm_register = true;
            card.can_clear_binding = true;
        }
    }

    card
}

/// 確認済み（Verified）の TX カードに、表示名・モード・操作可否を反映する。
fn apply_verified_tx(
    card: &mut TxCardView,
    facts: &SnapshotFacts,
    tx_id: &TxId,
    identity: IdentityBadge,
) {
    let stored_name = facts.config.display_name_for(tx_id).map(str::to_string);
    if let Some(name) = &stored_name {
        card.display_name_is_user_set = true;
        card.display_name = name.clone();
    }
    card.identity = identity;
    // 受信機単位では「下ボタンで操作する」のスイッチがモードになる。
    card.mode = facts.config.effective_mode(tx_id);
    card.mode_label = tx_mode_label(card.mode).to_string();
    card.can_toggle_mode = true;
    card.can_reconfirm_register = false;
    card.can_clear_binding = !matches!(tx_id, TxId::HardwareSerial(_));
    card.tx_id = Some(tx_id.clone());
}

/// 起動ショートカットが設定済みで、かつ有効な表記か。
pub fn launch_shortcut_configured(config: &AppConfig) -> bool {
    config
        .skydive_launch_shortcut
        .as_deref()
        .map(str::trim)
        .is_some_and(|raw| !raw.is_empty() && ShortcutSpec::parse(raw).is_ok())
}

/// 事実からダッシュボードのスナップショットを組み立てる（純粋関数）。
pub fn build_snapshot(facts: SnapshotFacts) -> DashboardSnapshot {
    let receiver_view = match &facts.receiver {
        Some(receiver) => ReceiverView {
            kind: RxKind::from_instance_id(&receiver.instance_id),
            model_label: receiver.model.label().to_string(),
            connected: true,
            connection_text: tr!("接続中", "Connected").to_string(),
            recognized_tx_count: 0,
            recognized_tx_text: String::new(),
        },
        None => ReceiverView {
            kind: RxKind::Unknown,
            model_label: tr!("未確認", "Unverified").to_string(),
            connected: false,
            connection_text: tr!("未接続", "Not connected").to_string(),
            recognized_tx_count: 0,
            recognized_tx_text: String::new(),
        },
    };

    let tx_cards = [
        build_tx_card(TxSlot::Tx1, &facts),
        build_tx_card(TxSlot::Tx2, &facts),
    ];

    let recognized_tx_count = tx_cards.iter().filter(|card| card.connected).count() as u8;
    let mut receiver_view = receiver_view;
    receiver_view.recognized_tx_count = recognized_tx_count;
    receiver_view.recognized_tx_text = trf!(
        "認識TX数: {recognized_tx_count} / 2",
        "Mics recognized: {recognized_tx_count} / 2"
    );

    let audio_path = AudioPathBanner {
        status: facts
            .audio_routing
            .unwrap_or(AudioRoutingStatus::Unverified),
        observed: facts.audio_routing.is_some() && facts.receiver.is_some(),
    };

    let launch_shortcut = facts
        .config
        .skydive_launch_shortcut
        .as_ref()
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty());

    let skydive = SkydiveStatusView {
        state: facts.skydive.state,
        state_label: skydive_state_label(facts.skydive.state).to_string(),
        reason: facts.skydive.reason.clone(),
        evidence: facts.skydive.evidence.clone(),
        last_result: facts.last_result.clone(),
        launch_shortcut,
    };

    let guard_warning = facts.guard_warning.clone().filter(|warning| warning.active);

    let settings = SettingsView {
        skydive_launch_shortcut: facts
            .config
            .skydive_launch_shortcut
            .as_ref()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty()),
        double_tap_window_ms: facts.config.effective_double_tap_window_ms(),
        double_press_verified: facts.config.double_press_verified,
        smart_single_press: facts.config.smart_single_press,
        autostart_enabled: facts.autostart_enabled,
        config_path: facts.config_path.clone(),
    };

    // UIPI 権限ブロック中で、かつ Skydive 操作ヘルパーが未接続のときだけ
    // 「管理者の確認が必要」とする（ヘルパー接続中は昇格ヘルパーが操作する）。
    let skydive_permission_required =
        facts.skydive.detail.uipi_blocked && !facts.skydive_helper.is_connected();
    let skydive_mic_active = facts.skydive.detail.capture.active();
    let mut status = derive_bridge_status(&StatusFacts {
        readiness: facts.control.readiness,
        skydive: facts.skydive.state,
        launch_shortcut_configured: launch_shortcut_configured(&facts.config),
        smart_single_press: facts.config.smart_single_press,
        dry_run: facts.dry_run,
        stop_unconfirmed: facts.control.stop_unconfirmed,
        skydive_permission_required,
        skydive_mic_active,
    });
    // マイクごとのカード（個体を観測している、またはこの 1 台を登録した）が出ている間は、
    // 押下はマイクごとのスイッチで決まる。受信機のスイッチには切り替えるものがない。
    let per_mic_cards = tx_cards
        .iter()
        .any(|card| card.connected && card.identity != IdentityBadge::ReceiverConsent);
    let button_control = ButtonControlView {
        available: facts.receiver.is_some()
            && facts.control.readiness != PressReadiness::MultipleReceivers
            && !per_mic_cards,
        enabled: facts
            .receiver
            .as_ref()
            .is_none_or(|receiver| facts.config.receiver_button_control(&receiver.instance_id)),
    };
    // With the picker or Dot in play, the sentence under the headline says
    // what the next press does in the chosen mode. Two things keep their own
    // wording: the red "stop not confirmed" alert, and dry run (nothing is
    // actually operated, whatever the button is set to).
    if facts.selector.epoch.is_some()
        && button_control.enabled
        && facts.control.readiness == PressReadiness::Ready
        && status.state != BridgeVisualState::StopUnconfirmedAlert
    {
        use smb_core::config::ButtonTarget;
        use smb_core::status::NextPress;
        let phase = facts.selector.phase;
        let prospect = PressProspect {
            stops_skydive: matches!(
                status.next_press,
                NextPress::StopListening | NextPress::StopTask
            ),
            dots_startable: facts.home.dots_window_present != Some(false),
            mic_busy: skydive_mic_active == Some(true)
                || facts.skydive.state == SkydiveState::Listening,
        };
        if phase.dots_active() {
            // Dot is the thing in progress: say so instead of "ready".
            status.headline_ja = phase.label().to_string();
        } else if facts.config.selector.target == ButtonTarget::Dots && !facts.dry_run {
            let (state, headline) = dots_only_headline(prospect);
            status.state = state;
            status.headline_ja = headline.to_string();
            status.next_press = NextPress::Nothing;
            status.attention = None;
        }
        // With the picker, a Skydive that needs the user (connect it, set
        // its launch shortcut, its state cannot be read) keeps the sentence
        // that says so: the picker's own sentence would hide what to do.
        let skydive_asks = facts.config.selector.target == ButtonTarget::Both
            && phase.is_resting()
            && status.attention.is_some();
        if phase.dots_active() || !(facts.dry_run || skydive_asks) {
            if let Some(text) = selector_next_press(phase, &facts.config.selector, prospect) {
                status.next_press_ja = text;
            }
        }
    }
    let listening_limit = ListeningLimitView {
        max_minutes: facts.config.max_listening_minutes,
        remaining_ms: facts.control.listening_remaining_ms,
    };

    DashboardSnapshot {
        home: facts.home,
        selector: facts.selector,
        selector_settings: facts.config.selector.clone(),
        overlay: facts.config.overlay,
        language: facts.config.language,
        status,
        last_feedback: facts.control.last_feedback.clone(),
        button_control,
        listening_limit,
        master_enabled: facts.config.master_enabled,
        dry_run: facts.dry_run,
        diagnostic_mode: facts.diagnostic_mode,
        rx: receiver_view,
        audio_path,
        tx_cards,
        skydive,
        skydive_helper: facts.skydive_helper.clone(),
        skydive_permission_required,
        skydive_mic_active,
        guard_warning,
        detection: facts.detection,
        settings,
        rx_manual_binding: facts.rx_manual_binding,
        rx_manual_registration_available: facts.rx_manual_registration_available,
        capabilities: capability_lines(&facts.capabilities),
        log: facts.log,
        now_ms: facts.now_ms,
        rx_count: usize::from(facts.receiver.is_some()),
        binding_revocations: 0,
        refocus_seq: 0,
        press_seq: 0,
        press_tx: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smb_core::capabilities::CapabilityMatrix;
    use smb_skydive::uia::UiSnapshot;

    fn not_running_report() -> StateReport {
        smb_skydive::evaluate_snapshot(&UiSnapshot::not_running())
    }

    fn base_facts() -> SnapshotFacts {
        SnapshotFacts {
            home: HomeStatus::default(),
            selector: SelectorView::default(),
            config: AppConfig::default(),
            dry_run: false,
            diagnostic_mode: DiagnosticMode::Normal,
            receiver: None,
            audio_routing: None,
            observations: Vec::new(),
            attributions: Vec::new(),
            rx_manual_binding: None,
            rx_manual_registration_available: false,
            skydive: not_running_report(),
            skydive_helper: SkydiveHelperView::disconnected(),
            last_result: None,
            guard_warning: None,
            detection: DetectionStatusView::default(),
            autostart_enabled: false,
            config_path: "C:\\temp\\config.json".to_string(),
            capabilities: CapabilityMatrix::default(),
            log: Vec::new(),
            now_ms: 1234,
            control: ControlFacts::default(),
        }
    }

    fn connected_receiver() -> ReceiverFacts {
        ReceiverFacts {
            instance_id: "usb:vid_2ca3:pid_4015:mi_04".to_string(),
            model: ReceiverModel::MicMini2S,
        }
    }

    #[test]
    fn uipi_block_needs_the_helper_until_it_is_connected() {
        // 前提: UIPI ブロックのフィクスチャ（WASAPI は「Skydive がマイク使用中」）。
        let mut facts = base_facts();
        facts.control.readiness = smb_core::status::PressReadiness::Ready;
        facts.skydive =
            smb_skydive::evaluate_snapshot(&smb_skydive::uia::fixtures::blocked_by_integrity(
                true,
                smb_skydive::CaptureState::Active,
            ));
        assert!(facts.skydive.detail.uipi_blocked);

        // ヘルパー未接続: 接続が必要（黄）＋「Skydive に接続…」を案内。
        let disconnected = build_snapshot(facts.clone());
        assert!(disconnected.skydive_permission_required);
        assert_eq!(
            disconnected.status.attention,
            Some(smb_core::status::Attention::AllowSkydiveControl)
        );
        assert_eq!(
            disconnected.status.next_press,
            smb_core::status::NextPress::Nothing
        );
        assert!(disconnected
            .status
            .headline_ja
            .contains("Skydive に接続していません"));
        assert!(disconnected
            .status
            .next_press_ja
            .contains("「Skydive に接続…」"));
        assert_eq!(
            disconnected.skydive_helper.state,
            SkydiveHelperState::Disconnected
        );
        assert!(disconnected.skydive_helper.can_enable());
        assert_eq!(disconnected.skydive_mic_active, Some(true));
        assert!(disconnected
            .skydive_mic_text()
            .contains("マイクを使っています"));

        // 確認中も「管理者の確認が必要」のまま（ボタンは押せない）。
        facts.skydive_helper = SkydiveHelperView::starting();
        let starting = build_snapshot(facts.clone());
        assert!(starting.skydive_permission_required);
        assert!(!starting.skydive_helper.can_enable());
        assert_eq!(starting.skydive_helper.state, SkydiveHelperState::Starting);

        // ヘルパー接続中: UIPI ブロック中でも権限ブロック扱いにはしない
        // （昇格ヘルパーが Skydive を操作する）。
        facts.skydive_helper = SkydiveHelperView::connected(4242);
        let connected = build_snapshot(facts.clone());
        assert!(!connected.skydive_permission_required);
        assert_ne!(
            connected.status.attention,
            Some(smb_core::status::Attention::AllowSkydiveControl)
        );
        assert_eq!(connected.skydive_helper.pid, Some(4242));
        assert!(connected.skydive_helper.is_connected());

        // WASAPI 未取得（None）は「未確認」と正直に出す。
        facts.skydive = not_running_report();
        let unknown = build_snapshot(facts.clone());
        assert_eq!(unknown.skydive_mic_active, None);
        assert!(unknown.skydive_mic_text().contains("未確認"));
        assert!(unknown.summary_lines().iter().any(|l| l.contains("未確認")));
    }

    #[test]
    fn log_ring_discards_oldest_and_keeps_order() {
        let mut ring = LogRing::new(3);
        for i in 0..5 {
            ring.push(LogEntry::info(i, format!("m{i}")));
        }
        assert_eq!(ring.len(), 3);
        let messages: Vec<String> = ring.iter().map(|e| e.message.clone()).collect();
        assert_eq!(messages, vec!["m2", "m3", "m4"]);
    }

    #[test]
    fn log_ring_revision_changes_on_every_push_even_when_full() {
        let mut ring = LogRing::new(2);
        assert_eq!(ring.revision(), 0);
        let mut seen = vec![ring.revision()];
        for i in 0..5 {
            ring.push(LogEntry::info(i, "x"));
            assert!(!seen.contains(&ring.revision()));
            seen.push(ring.revision());
        }
        // 容量で頭打ちになっても、追加したことは番号で分かる。
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.revision(), 5);
    }

    #[test]
    fn log_ring_default_capacity_is_bounded() {
        let mut ring = LogRing::default();
        for i in 0..(LOG_RING_CAPACITY + 10) {
            ring.push(LogEntry::info(i as u64, "x"));
        }
        assert_eq!(ring.len(), LOG_RING_CAPACITY);
        assert_eq!(ring.capacity(), LOG_RING_CAPACITY);
    }

    #[test]
    fn log_entry_formats_time_level_and_message() {
        let entry = LogEntry::warning(61_250, "状態不明");
        assert_eq!(entry.format_line(), "[  61:250] [警告] 状態不明");
    }

    #[test]
    fn serial_mask_shows_only_tail() {
        assert_eq!(mask_serial_tail("1234567890ABCD"), "…ABCD（14文字）");
        assert_eq!(mask_serial_tail("ABCD"), "****（4文字）");
        assert_eq!(mask_serial_tail("AB"), "****（2文字）");
        let masked = mask_serial_tail("SER1234567890AB");
        assert!(!masked.contains("SER1234"));
    }

    #[test]
    fn audio_banner_distinguishes_all_states() {
        let mono = AudioPathBanner {
            status: AudioRoutingStatus::MonoMixed,
            observed: true,
        };
        assert!(mono.headline().contains("混合"));
        assert!(!mono.headline().contains("未確認"));

        let stereo = AudioPathBanner {
            status: AudioRoutingStatus::StereoIndependent,
            observed: true,
        };
        assert!(stereo.headline().contains("独立ステレオ"));

        let safety = AudioPathBanner {
            status: AudioRoutingStatus::SafetyTrackMixed,
            observed: true,
        };
        assert!(safety.headline().contains("Safety Track"));

        let unverified = AudioPathBanner::default();
        assert!(unverified.headline().contains("未確認"));
        assert!(!unverified.headline().contains("混合"));
        assert!(!unverified.headline().contains("独立"));
        assert!(unverified.is_unverified());
    }

    #[test]
    fn audio_banner_explicitly_separates_from_operating_mode() {
        assert!(AUDIO_PATH_NOTE.contains("操作モード"));
        assert!(AUDIO_PATH_NOTE.contains("別"));
    }

    #[test]
    fn snapshot_without_receiver_shows_unverified_honestly() {
        let snapshot = build_snapshot(base_facts());
        assert!(!snapshot.rx.connected);
        assert_eq!(snapshot.rx.kind, RxKind::Unknown);
        assert_eq!(snapshot.rx.recognized_tx_count, 0);
        assert!(snapshot.rx.connection_text.contains("未接続"));
        assert!(snapshot.audio_path.is_unverified());
        for card in &snapshot.tx_cards {
            assert_eq!(card.identity, IdentityBadge::NotConnected);
            assert!(!card.connected);
            assert!(card.battery.is_none());
            assert!(!card.can_toggle_mode);
            assert!(!card.can_reconfirm_register);
            assert!(!card.can_clear_binding);
            assert!(card.summary_line().contains("電池: 未取得"));
        }
        assert!(snapshot.dry_run_text().contains("Live"));
        // 未確認機能は「未確認」と表示され、動作済みを装わない。
        assert!(snapshot
            .capabilities
            .iter()
            .all(|line| line.state_label == "未確認"));
    }

    #[test]
    fn verified_serial_tx_card_uses_profile_name_and_masked_serial() {
        let mut facts = base_facts();
        facts.receiver = Some(connected_receiver());
        let tx_id = TxId::HardwareSerial("1234567890ABCD".to_string());
        facts.observations.push(TxObservation {
            rx_instance_id: "usb:vid_2ca3:pid_4015:mi_04".to_string(),
            rx_serial: None,
            slot: TxSlot::Tx1,
            tx_serial: Some("1234567890ABCD".to_string()),
        });
        facts.attributions.push(TxAttribution::Verified {
            tx_id: tx_id.clone(),
            reason: "hardware serial".to_string(),
        });
        facts.config.tx_profiles.insert(
            tx_id.storage_key(),
            smb_core::config::TxProfile {
                display_name: Some("弟のマイク".to_string()),
                mode: TxMode::Skydive,
            },
        );

        let snapshot = build_snapshot(facts);
        assert_eq!(snapshot.rx.kind, RxKind::Standard);
        assert_eq!(snapshot.rx.model_label, "DJI Mic Mini 2S");
        assert_eq!(snapshot.rx.recognized_tx_count, 1);
        // マイクごとのカードが出ている間は、受信機のスイッチ（設定・トレイ）は使わない。
        assert!(!snapshot.button_control.available);
        let card = &snapshot.tx_cards[0];
        assert_eq!(card.display_name, "弟のマイク");
        assert!(card.display_name_is_user_set);
        assert_eq!(
            card.identity,
            IdentityBadge::SerialVerified {
                masked_serial: "…ABCD（14文字）".to_string()
            }
        );
        assert_eq!(card.mode, TxMode::Skydive);
        assert!(card.mode_label.contains("Skydive"));
        assert!(card.can_toggle_mode);
        assert!(!card.can_reconfirm_register);
        assert!(!card.can_clear_binding);
        // TX2 は未接続。
        assert_eq!(snapshot.tx_cards[1].identity, IdentityBadge::NotConnected);
    }

    #[test]
    fn ambiguous_tx_is_locked_and_offers_reconfirm_and_clear() {
        let mut facts = base_facts();
        facts.receiver = Some(connected_receiver());
        facts.observations.push(TxObservation {
            rx_instance_id: "usb:vid_2ca3:pid_4015:mi_04".to_string(),
            rx_serial: None,
            slot: TxSlot::Tx2,
            tx_serial: None,
        });
        facts.attributions.push(TxAttribution::Ambiguous {
            reason: "serial not available and no manual registration".to_string(),
        });

        let snapshot = build_snapshot(facts);
        let card = &snapshot.tx_cards[1];
        assert!(matches!(card.identity, IdentityBadge::Ambiguous { .. }));
        assert!(card.identity.label().contains("曖昧ロック中"));
        assert!(!card.can_toggle_mode);
        assert!(card.can_reconfirm_register);
        assert!(card.can_clear_binding);
        assert!(card.tx_id.is_none());
        // 未確認のため操作モード設定は不可。
        assert_eq!(card.mode, TxMode::Normal);
    }

    #[test]
    fn manual_verified_tx_offers_clear_binding() {
        let mut facts = base_facts();
        facts.receiver = Some(connected_receiver());
        let tx_id = TxId::ManualBinding("マイク 1".to_string());
        facts.observations.push(TxObservation {
            rx_instance_id: "usb:vid_2ca3:pid_4015:mi_04".to_string(),
            rx_serial: None,
            slot: TxSlot::Tx1,
            tx_serial: None,
        });
        facts.attributions.push(TxAttribution::Verified {
            tx_id: tx_id.clone(),
            reason: "manual".to_string(),
        });
        facts.config.tx_profiles.insert(
            tx_id.storage_key(),
            smb_core::config::TxProfile {
                display_name: Some("自分のマイク".to_string()),
                mode: TxMode::Normal,
            },
        );

        let snapshot = build_snapshot(facts);
        let card = &snapshot.tx_cards[0];
        assert_eq!(
            card.identity,
            IdentityBadge::ManualVerified {
                label: "マイク 1".to_string()
            }
        );
        assert!(card.can_toggle_mode);
        assert!(card.can_clear_binding);
        assert!(!card.can_reconfirm_register);
        assert_eq!(card.tx_id, Some(tx_id));
    }

    #[test]
    fn audio_routing_observed_only_with_receiver() {
        let mut facts = base_facts();
        facts.audio_routing = Some(AudioRoutingStatus::SafetyTrackMixed);
        // RX 未接続なら observed 扱いにしない。
        let snapshot = build_snapshot(facts);
        assert!(snapshot.audio_path.is_unverified());

        let mut facts = base_facts();
        facts.receiver = Some(connected_receiver());
        facts.audio_routing = Some(AudioRoutingStatus::MonoMixed);
        let snapshot = build_snapshot(facts);
        assert!(snapshot.audio_path.observed);
        assert!(snapshot.audio_path.headline().contains("混合"));
    }

    #[test]
    fn skydive_view_shows_state_reason_and_last_result() {
        let mut facts = base_facts();
        facts.skydive = not_running_report();
        facts.last_result = Some(ActionResultView {
            action: "start_listening",
            state_before: SkydiveState::IdleNotListening,
            dry_run: true,
            shortcut: None,
            app_launch: None,
            result: TargetResult::Rejected("dry-run: would invoke".to_string()),
            timestamp_ms: 500,
        });
        let snapshot = build_snapshot(facts);
        assert_eq!(snapshot.skydive.state, SkydiveState::NotRunning);
        assert!(snapshot.skydive.state_label.contains("未起動"));
        let last = snapshot.skydive.last_result.as_ref().unwrap();
        let text = last.summary();
        assert!(text.contains("Dry-Run"));
        assert!(text.contains("拒否"));
        assert!(snapshot.skydive.summary_line().contains("直近"));
    }

    #[test]
    fn inactive_guard_warning_is_not_shown() {
        let mut facts = base_facts();
        facts.guard_warning = Some(GuardWarningView {
            trigger: GuardTrigger::SystemResume,
            target: "Skydive".to_string(),
            detail: "cannot confirm".to_string(),
            at_ms: 10,
            active: false,
        });
        assert!(build_snapshot(facts).guard_warning.is_none());

        let mut facts = base_facts();
        facts.guard_warning = Some(GuardWarningView {
            trigger: GuardTrigger::AppExit,
            target: "Skydive".to_string(),
            detail: "still listening".to_string(),
            at_ms: 10,
            active: true,
        });
        let snapshot = build_snapshot(facts);
        let warning = snapshot.guard_warning.unwrap();
        assert!(warning.title().contains("Listen-Guard 警告"));
        assert!(warning.title().contains("アプリ終了"));
        assert!(warning.body().contains("Skydive の画面"));
        assert!(warning.body().contains("マイクミュート"));
    }

    #[test]
    fn settings_shortcut_cleared_shows_unset() {
        let mut facts = base_facts();
        facts.config.skydive_launch_shortcut = None;
        let snapshot = build_snapshot(facts);
        let text = snapshot.settings.shortcut_text();
        assert!(text.contains("未設定"));
        assert!(!text.contains("Ctrl+"));
        assert!(!text.contains("Alt+"));
        assert_eq!(snapshot.settings.double_tap_window_ms, 350);
        assert!(snapshot.settings.double_tap_text().contains("350"));
        assert!(snapshot.settings.autostart_text().contains("OFF"));
        assert!(snapshot.settings.autostart_text().contains("初期設定"));
    }

    #[test]
    fn settings_shortcut_valid_and_invalid_display() {
        let mut facts = base_facts();
        facts.config.skydive_launch_shortcut = Some("ctrl+shift+s".to_string());
        let snapshot = build_snapshot(facts);
        assert_eq!(snapshot.settings.shortcut_text(), "Ctrl+Shift+S");

        let mut facts = base_facts();
        facts.config.skydive_launch_shortcut = Some("Space".to_string());
        facts.autostart_enabled = true;
        let snapshot = build_snapshot(facts);
        let text = snapshot.settings.shortcut_text();
        assert!(text.contains("設定不正"));
        assert!(snapshot.settings.autostart_text().contains("ON"));
    }

    #[test]
    fn capability_lines_map_three_states() {
        let matrix = CapabilityMatrix::default()
            .with(Capability::TxUniqueId, SupportState::Verified)
            .with(Capability::LowerLongPress, SupportState::Unsupported);
        let lines = capability_lines(&matrix);
        assert_eq!(lines.len(), Capability::ALL.len());
        let find = |c: Capability| lines.iter().find(|l| l.capability == c).unwrap();
        assert_eq!(find(Capability::TxUniqueId).state_label, "確認済み");
        assert_eq!(
            find(Capability::LowerLongPress).state_label,
            "未対応（確認済み）"
        );
        assert_eq!(find(Capability::BatteryTelemetry).state_label, "未確認");
    }

    #[test]
    fn detection_status_lines_show_both_methods() {
        let view = DetectionStatusView {
            hid: DetectionMethodStatus {
                method: DetectionMethod::Hid,
                state: DetectionState::NotPresent,
                detail: "DJI HID コレクションなし".to_string(),
            },
            bulk: DetectionMethodStatus {
                method: DetectionMethod::WinUsbPassiveBulk,
                state: DetectionState::NotBound,
                detail: "MI_04 は WinUSB 未バインド (Problem 28)".to_string(),
            },
        };
        let lines = view.lines();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("HID"));
        assert!(lines[0].contains("未検出"));
        assert!(lines[1].contains("WinUSB パッシブ Bulk"));
        assert!(lines[1].contains("未バインド"));
        assert!(view.summary_line().contains("未バインド"));
    }

    #[test]
    fn rx_kind_classification() {
        assert_eq!(
            RxKind::from_instance_id("USB\\VID_2CA3&PID_4015&MI_04\\x"),
            RxKind::Standard
        );
        assert_eq!(
            RxKind::from_instance_id("USB\\VID_2CA3&PID_4115&MI_04\\x"),
            RxKind::CompatibleDji
        );
        assert_eq!(
            RxKind::from_instance_id("usb:vid_2ca3:pid_4011:mi_06"),
            RxKind::Mobile
        );
        assert_eq!(RxKind::from_instance_id("mock-rx-1"), RxKind::Unknown);
        assert_eq!(
            RxKind::from_instance_id("USB\\VID_1234&PID_4015&MI_04\\x"),
            RxKind::Unknown
        );
    }

    #[test]
    fn battery_view_text_shows_raw_gauge_not_percent() {
        let battery = BatteryView {
            gauge_raw: Some(5),
            charging: true,
        };
        let text = battery.text();
        // 向きが未確認の生値なので「5/7 残っている」とも % とも表示しない。
        assert!(text.contains("生値 5"));
        assert!(text.contains("未確認"));
        assert!(!text.contains("5/7"));
        assert!(text.contains("充電中"));
        assert!(!text.contains('%'));
        assert_eq!(battery.short_label(), "充電中");
        let idle = BatteryView {
            gauge_raw: Some(2),
            charging: false,
        };
        assert_eq!(idle.short_label(), "電池 生値2");
        assert!(!idle.short_label().contains('/'));
        let none = BatteryView {
            gauge_raw: None,
            charging: false,
        };
        assert!(none.text().contains("生値なし"));
    }

    const RX_HID_ID: &str = "hid:vid_2ca3:pid_4015:mi_03:col01";

    /// 受信機が 1 台つながっている状態。`button_control` が true なら何も保存されて
    /// いない（最初からオン）、false ならユーザーがオフにした状態。
    fn receiver_facts(button_control: bool) -> SnapshotFacts {
        let mut facts = base_facts();
        facts.config.master_enabled = true;
        if !button_control {
            assert!(facts.config.set_receiver_button_control(RX_HID_ID, false));
        }
        facts.receiver = Some(ReceiverFacts {
            instance_id: RX_HID_ID.to_string(),
            model: ReceiverModel::MicMini2S,
        });
        facts.control.readiness = if button_control {
            PressReadiness::Ready
        } else {
            PressReadiness::ButtonControlOff
        };
        facts
    }

    #[test]
    fn a_connected_receiver_shows_as_the_tx1_card_with_the_switch_as_its_mode() {
        // 許可の手順は無い。何も保存されていない受信機が、最初からオンで出る。
        let facts = receiver_facts(true);
        assert!(facts.config.receiver_consents.is_empty());
        let snapshot = build_snapshot(facts);
        let card = &snapshot.tx_cards[0];
        assert!(card.connected);
        assert_eq!(card.identity, IdentityBadge::ReceiverConsent);
        assert!(card.identity.is_verified());
        assert_eq!(card.mode, TxMode::Skydive);
        assert!(card.can_toggle_mode);
        assert_eq!(card.tx_id, TxId::receiver_scope(RX_HID_ID));
        // TX2 には割り当てない。TX 個体のプロファイルも作らない。
        assert!(!snapshot.tx_cards[1].connected);
        assert_eq!(
            snapshot.button_control,
            ButtonControlView {
                available: true,
                enabled: true
            }
        );

        // オフにしたことだけが残り、表示もオフになる。
        let snapshot = build_snapshot(receiver_facts(false));
        assert_eq!(snapshot.tx_cards[0].mode, TxMode::Normal);
        assert_eq!(
            snapshot.button_control,
            ButtonControlView {
                available: true,
                enabled: false
            }
        );

        // 受信機が無いときは切り替えられない。スイッチは既定のオンを示す。
        let snapshot = build_snapshot(base_facts());
        assert_eq!(
            snapshot.button_control,
            ButtonControlView {
                available: false,
                enabled: true
            }
        );
        assert_eq!(snapshot.button_control, ButtonControlView::default());
        assert!(!snapshot.tx_cards[0].connected);

        // 受信機が複数のときも切り替えられない（どの受信機か決められない）。
        let mut facts = receiver_facts(true);
        facts.control.readiness = PressReadiness::MultipleReceivers;
        assert!(!build_snapshot(facts).button_control.available);
    }

    #[test]
    fn snapshot_carries_the_six_colour_status_feedback_and_limit() {
        use smb_core::status::{BridgeVisualState, NextPress, NoActionReason};

        // 待機中（緑）: 押すと聞き取り開始。
        let mut facts = receiver_facts(true);
        facts.skydive.state = SkydiveState::IdleNotListening;
        let snapshot = build_snapshot(facts);
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);
        assert_eq!(snapshot.status.next_press, NextPress::StartListening);
        assert_eq!(snapshot.listening_limit.max_minutes, Some(10));

        // 聞き取り中（青）と残り時間。
        let mut facts = receiver_facts(true);
        facts.skydive.state = SkydiveState::Listening;
        facts.control.listening_remaining_ms = Some(123_000);
        let snapshot = build_snapshot(facts);
        assert_eq!(snapshot.status.state, BridgeVisualState::Listening);
        assert_eq!(snapshot.listening_limit.remaining_ms, Some(123_000));

        // 停止未確認（赤）は他のどの状態よりも優先する。
        let mut facts = receiver_facts(true);
        facts.skydive.state = SkydiveState::Listening;
        facts.control.stop_unconfirmed = true;
        let snapshot = build_snapshot(facts);
        assert_eq!(
            snapshot.status.state,
            BridgeVisualState::StopUnconfirmedAlert
        );

        // Skydive が未起動で起動ショートカット未設定なら緑にしない。
        let mut facts = receiver_facts(true);
        facts.config.skydive_launch_shortcut = None;
        facts.skydive.state = SkydiveState::NotRunning;
        let snapshot = build_snapshot(facts);
        assert_ne!(snapshot.status.state, BridgeVisualState::Ready);
        assert_eq!(snapshot.status.next_press, NextPress::Nothing);
        let mut facts = receiver_facts(true);
        facts.skydive.state = SkydiveState::NotRunning;
        facts.config.skydive_launch_shortcut = Some("Ctrl+Alt+S".to_string());
        let snapshot = build_snapshot(facts);
        assert_eq!(
            snapshot.status.next_press,
            NextPress::LaunchAndStartListening
        );

        // 何もしなかった押下の理由は平易な日本語でそのまま届く。
        let mut facts = receiver_facts(true);
        facts.control.last_feedback = Some(PressFeedback::nothing_done(
            NoActionReason::TargetStateUnknown,
        ));
        let snapshot = build_snapshot(facts);
        let feedback = snapshot.last_feedback.expect("feedback");
        assert!(feedback.message_ja.contains("何もしませんでした"));

        // オフにしている間は、押しても何も起きないと伝える。
        let snapshot = build_snapshot(receiver_facts(false));
        assert_eq!(snapshot.status.state, BridgeVisualState::Inactive);
        assert_eq!(snapshot.status.next_press, NextPress::Nothing);

        let text = build_snapshot(base_facts()).summary_lines().join("\n");
        assert!(text.contains("いま下ボタンを押すと"));
        assert!(text.contains("聞き取りの上限時間: 10 分"));
    }

    #[test]
    fn battery_telemetry_reaches_the_matching_tx_card_only() {
        let mut facts = base_facts();
        facts.receiver = Some(ReceiverFacts {
            instance_id: "rx-1".to_string(),
            model: ReceiverModel::MicMini2S,
        });
        facts.observations = vec![TxObservation {
            rx_instance_id: "rx-1".to_string(),
            rx_serial: None,
            slot: TxSlot::Tx1,
            tx_serial: Some("TXA00000000001".to_string()),
        }];
        facts.attributions = vec![TxAttribution::Verified {
            tx_id: TxId::hardware_serial("TXA00000000001").unwrap(),
            reason: "serial".to_string(),
        }];
        facts.control.telemetry = vec![TxTelemetry {
            slot: TxSlot::Tx1,
            battery_gauge_raw: Some(3),
            charging: true,
            muted: false,
            recording: false,
            noise_cancelling: false,
            gain_db: 0,
        }];
        let snapshot = build_snapshot(facts);
        assert_eq!(
            snapshot.tx_cards[0].battery,
            Some(BatteryView {
                gauge_raw: Some(3),
                charging: true,
            })
        );
        assert!(snapshot.tx_cards[1].battery.is_none());
        assert!(snapshot.tx_cards[0].summary_line().contains("生値 3"));
    }

    #[test]
    fn tray_tooltip_contains_key_states() {
        let snapshot = build_snapshot(base_facts());
        let tip = snapshot.tray_tooltip();
        assert!(!tip.contains("マスター"));
        assert!(tip.contains("未接続"));
        assert!(tip.contains("未起動"));
    }

    #[test]
    fn summary_lines_cover_all_display_items() {
        let snapshot = build_snapshot(base_facts());
        let text = snapshot.summary_lines().join("\n");
        for needle in [
            "Dry-Run:",
            "RX:",
            "音声経路:",
            "操作モードとは別",
            "TX1",
            "TX2",
            "Skydive:",
            "検出方法 HID",
            "検出方法 WinUSB パッシブ Bulk",
            "起動ショートカット:",
            "二連続押下判定窓: 350 ms",
            "作業中の1回押しで停止: ON",
            VOLUME_UP_SUPPRESSION_LINE,
            "自動起動: OFF",
            "機能確認",
        ] {
            assert!(text.contains(needle), "missing {needle} in:\n{text}");
        }
    }

    #[test]
    fn manual_rx_binding_card_shows_manual_identity_and_allows_mode_toggle() {
        let mut facts = base_facts();
        facts.receiver = Some(connected_receiver());
        let rx_id = "usb:vid_2ca3:pid_4015:mi_04".to_string();
        let tx_id = TxId::ManualBinding(format!("{rx_id}:HID単体RX"));
        facts.config.set_tx_mode(&tx_id, TxMode::Skydive);
        facts.rx_manual_binding = Some(RxManualBindingFacts {
            rx_instance_id: rx_id.clone(),
            label: "HID単体RX".to_string(),
            tx_id: tx_id.clone(),
        });
        facts.rx_manual_registration_available = false;

        let snapshot = build_snapshot(facts);
        let tx1 = &snapshot.tx_cards[0];
        assert_eq!(
            tx1.identity,
            IdentityBadge::ManualVerified {
                label: "HID単体RX".to_string()
            }
        );
        assert!(tx1.connected);
        assert!(tx1.can_toggle_mode);
        assert!(tx1.can_clear_binding);
        assert!(!tx1.can_reconfirm_register);
        assert_eq!(tx1.mode, TxMode::Skydive);
        assert_eq!(snapshot.tx_cards[1].identity, IdentityBadge::NotConnected);
        assert!(!snapshot.tx_cards[1].can_toggle_mode);
        assert!(snapshot.rx_manual_binding.is_some());
        assert!(!snapshot.rx_manual_registration_available);
    }

    #[test]
    fn a_receiver_without_a_registration_is_the_receiver_card_and_offers_none() {
        // TX を観測していない受信機は、登録を申し込む前から受信機単位で使える。
        // そのため TX1 に「手動登録」の申し込みは出ない。
        let mut facts = base_facts();
        facts.receiver = Some(connected_receiver());
        facts.rx_manual_registration_available = true;

        let snapshot = build_snapshot(facts);
        assert_eq!(
            snapshot.tx_cards[0].identity,
            IdentityBadge::ReceiverConsent
        );
        assert!(snapshot.tx_cards[0].connected);
        assert!(!snapshot.tx_cards[0].can_reconfirm_register);
        assert!(!snapshot.tx_cards[1].can_reconfirm_register);
        assert!(!snapshot.tx_cards[1].connected);
        assert!(snapshot.rx_manual_registration_available);
        // 受信機単位のときは、受信機のスイッチ（設定・トレイ）で切り替えられる。
        assert!(snapshot.button_control.available);
        assert!(snapshot.button_control.enabled);
    }

    fn prospect(dots: bool) -> PressProspect {
        PressProspect {
            stops_skydive: false,
            dots_startable: dots,
            mic_busy: false,
        }
    }

    fn settings_for(target: smb_core::config::ButtonTarget) -> smb_core::config::SelectorSettings {
        smb_core::config::SelectorSettings {
            target,
            ..Default::default()
        }
    }

    #[test]
    fn the_home_sentence_says_what_a_press_does_for_each_button_target() {
        use crate::selector::SelectorPhase;
        use smb_core::config::ButtonTarget;
        let idle = SelectorPhase::Idle;
        let say = |target, prospect| selector_next_press(idle, &settings_for(target), prospect);
        let busy = PressProspect {
            mic_busy: true,
            ..prospect(true)
        };
        let stops = PressProspect {
            stops_skydive: true,
            ..prospect(true)
        };

        // The picker.
        assert_eq!(
            say(ButtonTarget::Both, prospect(true)).unwrap(),
            "下ボタンを押すと、Skydive と Dot から選べます"
        );
        // It opens without ChatGPT too (Skydive can still be chosen).
        assert_eq!(
            say(ButtonTarget::Both, prospect(false)),
            say(ButtonTarget::Both, prospect(true))
        );
        // A press that goes to Skydive (it stops it, or Skydive holds the
        // microphone) keeps the Skydive sentence.
        assert_eq!(say(ButtonTarget::Both, busy), None);
        assert_eq!(say(ButtonTarget::Both, stops), None);

        // Skydive only: always the Skydive sentence.
        for prospect in [prospect(true), prospect(false), busy, stops] {
            assert_eq!(say(ButtonTarget::Skydive, prospect), None);
        }

        // Dot only: Skydive is never operated, so even "stops" does not apply.
        assert_eq!(
            say(ButtonTarget::Dots, prospect(true)).unwrap(),
            "下ボタンを押すと Dot の音声入力を始めます"
        );
        assert_eq!(
            say(ButtonTarget::Dots, stops),
            say(ButtonTarget::Dots, prospect(true))
        );
        assert!(say(ButtonTarget::Dots, prospect(false))
            .unwrap()
            .starts_with("ChatGPT アプリを開くと"));
        assert!(say(ButtonTarget::Dots, busy)
            .unwrap()
            .contains("Dot を始めません"));
    }

    #[test]
    fn the_home_sentence_follows_the_picker_and_dots_in_both_languages() {
        use crate::selector::{Notice, SelectorPhase};
        use smb_core::config::{ButtonTarget, SelectorOrder};
        use smb_core::i18n::{with_language, Language};
        let listening = |submit| SelectorPhase::DotsListening {
            started_ms: 0,
            expires_ms: 1,
            delay_ms: 0,
            submit,
            undo_ms: 0,
        };
        let picker = |preview| SelectorPhase::Selecting {
            started_ms: 0,
            beat_ms: 900,
            order: SelectorOrder::SkydiveFirst,
            preview,
        };
        let phases = [
            SelectorPhase::Idle,
            SelectorPhase::Notice {
                until_ms: 1,
                notice: Notice::MicBusy,
            },
            picker(false),
            SelectorPhase::DotsStarting {
                started_ms: 0,
                due_ms: 1,
                timeout_ms: 2,
                undo: true,
            },
            SelectorPhase::DotsStarting {
                started_ms: 0,
                due_ms: 1,
                timeout_ms: 2,
                undo: false,
            },
            listening(true),
            listening(false),
            SelectorPhase::DotsCancelling {
                due_ms: 1,
                timeout_ms: 2,
            },
            SelectorPhase::DotsPending {
                due_ms: 1,
                timeout_ms: 2,
            },
        ];
        let busy = PressProspect {
            mic_busy: true,
            ..prospect(true)
        };
        for target in [ButtonTarget::Both, ButtonTarget::Dots] {
            let settings = settings_for(target);
            for phase in phases {
                for prospect in [prospect(true), prospect(false), busy] {
                    if target == ButtonTarget::Both && phase.is_resting() && prospect.mic_busy {
                        // The press goes to Skydive: its own sentence.
                        assert_eq!(selector_next_press(phase, &settings, prospect), None);
                        continue;
                    }
                    let ja = selector_next_press(phase, &settings, prospect).unwrap();
                    let en = with_language(Language::En, || {
                        selector_next_press(phase, &settings, prospect).unwrap()
                    });
                    assert!(
                        ja.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)),
                        "{ja}"
                    );
                    assert!(en.is_ascii(), "{phase:?}: {en}");
                }
            }
        }
        // A Dot session reads the same whatever the button controls.
        for phase in &phases[3..] {
            assert_eq!(
                selector_next_press(*phase, &settings_for(ButtonTarget::Skydive), prospect(true)),
                selector_next_press(*phase, &settings_for(ButtonTarget::Both), prospect(true)),
            );
        }
        // The settings preview does not change what the home screen says.
        assert_eq!(
            selector_next_press(
                picker(true),
                &settings_for(ButtonTarget::Both),
                prospect(true)
            ),
            None
        );
    }

    /// A consented, ready receiver with the selector running and Skydive idle.
    fn selector_facts(target: smb_core::config::ButtonTarget) -> SnapshotFacts {
        let mut facts = receiver_facts(true);
        facts.config.selector.target = target;
        facts.selector.epoch = Some(std::time::Instant::now());
        facts.home.dots_window_present = Some(true);
        facts.skydive = smb_skydive::evaluate_snapshot(&smb_skydive::uia::fixtures::idle());
        facts
    }

    #[test]
    fn the_home_status_matches_what_the_button_controls() {
        use smb_core::config::ButtonTarget;
        use smb_core::status::NextPress;

        let both = build_snapshot(selector_facts(ButtonTarget::Both));
        assert_eq!(both.status.state, BridgeVisualState::Ready);
        assert_eq!(
            both.status.next_press_ja,
            "下ボタンを押すと、Skydive と Dot から選べます"
        );

        let skydive = build_snapshot(selector_facts(ButtonTarget::Skydive));
        assert_eq!(skydive.status.state, BridgeVisualState::Ready);
        assert_eq!(skydive.status.next_press, NextPress::StartListening);
        assert_eq!(
            skydive.status.next_press_ja,
            "下ボタンを押すと Skydive に話しかけられます"
        );

        let dots = build_snapshot(selector_facts(ButtonTarget::Dots));
        assert_eq!(dots.status.state, BridgeVisualState::Ready);
        assert_eq!(dots.status.headline_ja, "準備 OK");
        assert_eq!(
            dots.status.next_press_ja,
            "下ボタンを押すと Dot の音声入力を始めます"
        );
        assert_eq!(dots.status.next_press, NextPress::Nothing);
    }

    #[test]
    fn dots_only_does_not_ask_for_anything_skydive_needs() {
        use smb_core::config::ButtonTarget;
        use smb_core::status::Attention;

        // Skydive is not on screen and no launch shortcut is set. With the
        // picker or Skydive only, that needs attention…
        let without_skydive = |target| {
            let mut facts = selector_facts(target);
            facts.skydive = not_running_report();
            facts.config.skydive_launch_shortcut = None;
            build_snapshot(facts)
        };
        for target in [ButtonTarget::Both, ButtonTarget::Skydive] {
            let snapshot = without_skydive(target);
            assert_eq!(snapshot.status.state, BridgeVisualState::NeedsAttention);
            assert_eq!(
                snapshot.status.attention,
                Some(Attention::ConfigureLaunchShortcut)
            );
        }
        // …but Dot only is simply ready.
        let snapshot = without_skydive(ButtonTarget::Dots);
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);
        assert_eq!(snapshot.status.attention, None);
        assert_eq!(snapshot.status.headline_ja, "準備 OK");

        // Without the ChatGPT window, the one thing to do is to open it.
        let mut facts = selector_facts(ButtonTarget::Dots);
        facts.home.dots_window_present = Some(false);
        let snapshot = build_snapshot(facts);
        assert_eq!(snapshot.status.state, BridgeVisualState::NeedsAttention);
        assert_eq!(snapshot.status.headline_ja, "ChatGPT が開いていません");
        assert_eq!(snapshot.status.attention, None);
        assert!(snapshot
            .status
            .next_press_ja
            .starts_with("ChatGPT アプリを開くと"));

        // While Skydive listens, a press starts nothing and stops nothing.
        let mut facts = selector_facts(ButtonTarget::Dots);
        facts.skydive = smb_skydive::evaluate_snapshot(&smb_skydive::uia::fixtures::listening());
        let snapshot = build_snapshot(facts);
        assert_eq!(snapshot.status.state, BridgeVisualState::Inactive);
        assert_eq!(
            snapshot.status.headline_ja,
            "Skydive がマイクを使っています"
        );
        assert!(snapshot.status.next_press_ja.contains("Dot を始めません"));
    }

    #[test]
    fn with_the_picker_a_skydive_that_needs_the_user_keeps_its_own_guidance() {
        use smb_core::config::ButtonTarget;
        use smb_core::status::Attention;
        use smb_core::target::SkydiveState;
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;
        type Arrange = fn(&mut SnapshotFacts);
        let cases: [(Attention, Arrange); 3] = [
            // Not on screen and no launch shortcut to bring it up.
            (Attention::ConfigureLaunchShortcut, |facts| {
                facts.config.skydive_launch_shortcut = None;
                facts.skydive =
                    smb_skydive::evaluate_snapshot(&smb_skydive::UiSnapshot::not_running());
            }),
            // Windows hides Skydive until the helper is connected.
            (Attention::AllowSkydiveControl, |facts| {
                facts.skydive = smb_skydive::evaluate_snapshot(&fixtures::blocked_by_integrity(
                    false,
                    CaptureState::Inactive,
                ));
            }),
            // Its state cannot be read.
            (Attention::SkydiveStateUnknown, |facts| {
                facts.skydive.state = SkydiveState::Unknown;
            }),
        ];
        for (attention, arrange) in cases {
            for language in [smb_core::i18n::Language::Ja, smb_core::i18n::Language::En] {
                smb_core::i18n::with_language(language, || {
                    let status = |target| {
                        let mut facts = selector_facts(target);
                        arrange(&mut facts);
                        build_snapshot(facts).status
                    };
                    let alone = status(ButtonTarget::Skydive);
                    let picker = status(ButtonTarget::Both);
                    assert_eq!(alone.attention, Some(attention));
                    // The whole status is the one of the button set to
                    // Skydive only: what is wrong, and what to do about it.
                    assert_eq!(picker, alone, "{attention:?}");
                    assert!(
                        !picker.next_press_ja.contains("Dot"),
                        "{attention:?}: {}",
                        picker.next_press_ja
                    );
                });
            }
        }
        // Nothing to ask of the user: the picker is offered as before.
        let ready = build_snapshot(selector_facts(ButtonTarget::Both)).status;
        assert_eq!(ready.attention, None);
        assert_eq!(
            ready.next_press_ja,
            "下ボタンを押すと、Skydive と Dot から選べます"
        );
    }

    #[test]
    fn the_stop_alert_and_dry_run_keep_their_own_wording_in_every_mode() {
        use smb_core::config::ButtonTarget;
        for target in [
            ButtonTarget::Both,
            ButtonTarget::Skydive,
            ButtonTarget::Dots,
        ] {
            let mut facts = selector_facts(target);
            facts.control.stop_unconfirmed = true;
            let alert = build_snapshot(facts);
            assert_eq!(alert.status.state, BridgeVisualState::StopUnconfirmedAlert);
            assert!(
                alert.status.next_press_ja.contains("Skydive の画面で"),
                "{target:?}: {}",
                alert.status.next_press_ja
            );

            let mut facts = selector_facts(target);
            facts.dry_run = true;
            let dry = build_snapshot(facts);
            assert_eq!(dry.status.headline_ja, "お試しモードです", "{target:?}");
            assert!(dry.status.next_press_ja.contains("記録だけ"), "{target:?}");
        }
    }
}
