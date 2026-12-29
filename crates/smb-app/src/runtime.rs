//! バックグラウンド監視ワーカー（`BridgeEngine` + `SkydiveController` + `ListenGuard` 統合）.
//!
//! ワーカーは専用スレッド上で動き、UI からは有界チャネルで [`RuntimeCommand`] を
//! 受け取る。共有スナップショット（`Arc<Mutex<DashboardSnapshot>>`）を更新したら
//! 通知コールバックを呼ぶ（UI 側は `PostMessageW` でウィンドウへ通知する）。
//!
//! - 起動時は読み取り専用プローブのみを実行し、ドライバー・レジストリ・音声設定は
//!   一切変更しない。
//! - スリープ復帰・デバイス構成変化・終了時は `BridgeEngine` の安全通知
//!   （`on_sleep_resume` / `on_app_exit`）を呼び、Listen-Guard がアプリ所有の
//!   聞き取りだけを停止試行する。「下ボタンで Skydive を操作」を OFF にしたときも同じ。
//! - 操作の ON/OFF は「下ボタンで Skydive を操作」の 1 つだけ。エンジンのマスター
//!   スイッチはこのアプリでは常に有効にする（[`RuntimeWorker::new`]）。以前あった
//!   「一時停止」スイッチは同じことを二重に切り替えるだけだったので廃止した。
//!   確認できなかった場合は警告バナーを立てる。
//! - 自動起動のレジストリ操作は、ユーザーが明示的に ON/OFF を指示したコマンド
//!   （[`RuntimeCommand::SetAutostart`] / [`RuntimeCommand::ToggleAutostart`]）でのみ行う。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use smb_core::capabilities::{Capability, SupportState};
use smb_core::config::AppConfig;
use smb_core::identity::{TxId, TxSlot};
use smb_core::mode::TxMode;
use smb_core::parse_device_id;
use smb_core::status::{NoActionReason, PressFeedback};
use smb_core::target::{ActionTarget, GuardEvent, GuardTrigger, TargetResult};
use smb_core::volume_suppression::{VolumeSuppressionGate, VolumeSuppressionStats};
use smb_dji::adapter::ReceiverAdapter;
use smb_dji::duml::ReceiverModel;
use smb_dji::engine::{ActionOutcome, BridgeEngine, EngineEvent};
use smb_skydive::{
    ExecutionMode, HelperEnableOutcome, HelperStatus, IntentRecord, LightSignal, ShortcutSender,
    ShortcutSpec, SkydiveController, SkydiveUiBackend, StateReport,
};

use crate::autostart::AutoStartBackend;
use crate::model::{
    build_snapshot, default_tx_name, ActionResultView, ControlFacts, DashboardSnapshot,
    DetectionMethod, DetectionMethodStatus, DetectionState, DetectionStatusView, DiagnosticMode,
    GuardWarningView, LogEntry, LogRing, ReceiverFacts, RxManualBindingFacts, SkydiveHelperView,
    SnapshotFacts,
};
use crate::storage;
#[cfg(windows)]
use crate::volume_hook::VolumeUpHook;

/// ワーカーの周回間隔（ms）。
pub const WORKER_TICK_INTERVAL_MS: u64 = 200;
/// Skydive の軽量信号（プロセス・ウィンドウ一覧・キャプチャセッション）を確認する間隔（ms）。
///
/// この確認は Skydive のプロセスへ何も問い合わせない。Skydive の画面（UI Automation）を
/// 読むのは、軽量信号が変化したとき・ボタンが押されたとき・ヘルパーを接続したときだけで、
/// 待機中は 0 回である（[`ObserveSchedule`]）。軽量信号を持たない対象（テスト用のモック等）
/// だけは、この間隔で状態そのものを読む。
pub const SKYDIVE_OBSERVE_INTERVAL_MS: u64 = 1000;
/// 軽量信号の変化から最初に画面を読むまでの待ち時間（ms）。続けて起きた変化を 1 回にまとめる。
pub const OBSERVE_DEBOUNCE_MS: u64 = 250;
/// 最後の変化から、落ち着いた後の画面をもう一度読むまでの時間（ms）。
pub const OBSERVE_CONFIRM_MS: u64 = 1500;
/// 画面が切り替わりの途中（読めるのに状態を判定できない）のとき、読み直す間隔（ms）。
pub const TRANSITION_REREAD_INTERVAL_MS: u64 = 1000;
/// 切り替わりの途中の読み直しを続ける上限（ms）。過ぎたら次の変化・操作まで読まない。
pub const TRANSITION_FOLLOW_MS: u64 = 20_000;
/// 画面の切り替わりで一瞬だけ状態を判定できなくなったとき、表示を直前の状態のまま
/// 保つ時間（ms）。
///
/// Skydive は待機中から聞き取り中へ移るアニメーションの途中、ごく短い間だけ
/// 「ピルは出たが Stop ボタンがまだ無い」ような画面になる。そのたびに表示を
/// 「状態を読めません」（オレンジ）へ切り替えると、すぐ青に変わるまでの 0.5〜1 秒
/// だけ点滅して見える。これは **表示だけ** の猶予で、下ボタンが押されたときの
/// 判定は毎回その場で画面を読み直して行う（猶予中でも、読めなければ何も操作しない）。
pub const TRANSITION_GRACE_MS: u64 = 2_500;
/// コマンドチャネルの容量（UI からの連打で溢れた場合は破棄する）。
pub const COMMAND_CHANNEL_CAPACITY: usize = 64;

// ---------------------------------------------------------------------------
// ターゲット抽象
// ---------------------------------------------------------------------------

/// ランタイムが要求するターゲット機能（`SkydiveController` が実装する）。
pub trait RuntimeTarget: ActionTarget {
    /// 現在の実行モード。
    fn execution_mode(&self) -> ExecutionMode;
    /// 実行モードを切り替える。
    fn set_execution_mode(&mut self, mode: ExecutionMode);
    /// 状態を観測してレポートを返す。
    fn observe_report(&self) -> StateReport;
    /// 直前のボタン判定で観測した画面を再読み取りせずに受け取る。
    fn last_observation(&self) -> Option<StateReport> {
        None
    }
    /// 直近の起動ショートカット経由 `start_listening` が `Confirmed` に
    /// なったときに実際に確認した `Listening` レポートを 1 回だけ取り出す。
    fn take_confirmed_launch_listening(&mut self) -> Option<StateReport> {
        None
    }
    /// 意図ログ全体への参照。
    fn intent_log_records(&self) -> &[IntentRecord];
    /// Skydive 起動ショートカット設定を反映する。
    fn set_launch_shortcut(&mut self, shortcut: Option<ShortcutSpec>);
    /// Skydive 操作ヘルパー（極小昇格ヘルパー）の状態。
    ///
    /// ヘルパーを持たないターゲットは「未接続」を返す。
    fn helper_status(&self) -> HelperStatus {
        HelperStatus::Disconnected
    }
    /// Skydive 操作ヘルパーを有効化する（UAC 確認と接続待ちを伴う。
    /// ワーカースレッド上で呼ばれ、UI スレッドは固めない）。
    fn enable_helper(&mut self) -> HelperEnableOutcome {
        HelperEnableOutcome::Failed("この構成では Skydive 操作ヘルパーを利用できません".to_string())
    }
    /// Skydive 操作ヘルパーを切断する（Shutdown 送信＋切断）。
    fn disable_helper(&mut self) {}
    /// Skydive のプロセスへ問い合わせずに読める軽量信号。
    ///
    /// `None`（既定）は「軽量信号を持たない」。その場合は従来どおり状態を定期的に読む。
    fn light_signal(&self) -> Option<LightSignal> {
        None
    }
}

/// Skydive の画面を読むきっかけになる、軽い観測値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObserveTrigger {
    /// Skydive のプロセス・ウィンドウ一覧・キャプチャセッション。
    pub signal: LightSignal,
    /// Skydive 操作ヘルパーが接続中か（接続・切断で読める範囲が変わる）。
    pub helper_connected: bool,
}

/// Skydive の画面をいつ読むかの予定（時刻は起動からの経過 ms）。
///
/// 画面の読み取りは Skydive の UI スレッドで処理される。そのスレッドは Skydive の
/// グローバル入力フックも受け持つため、周期的に読むと PC 全体の入力が重くなる。
/// そこで軽量信号（[`ObserveTrigger`]）だけを周期的に確認し、変化したときに限って
/// 画面を読む。変化の直後は画面がまだ切り替わりの途中のことがあるので、
/// [`OBSERVE_DEBOUNCE_MS`] 後に 1 回、最後の変化から [`OBSERVE_CONFIRM_MS`] 後に
/// もう 1 回読む。変化がなければ何も予定しない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObserveSchedule {
    last: Option<ObserveTrigger>,
    read_at_ms: Option<u64>,
    confirm_at_ms: Option<u64>,
}

impl ObserveSchedule {
    /// 軽量信号を記録する。前回と違っていれば画面の読み取りを予定して `true` を返す。
    /// 初回は比べる相手がないので、変化として扱う。
    pub fn note_signal(&mut self, now_ms: u64, trigger: ObserveTrigger) -> bool {
        if self.last.as_ref() == Some(&trigger) {
            return false;
        }
        self.last = Some(trigger);
        // 続けて変化しても、最初の読み取りは遅らせない（まとめて 1 回）。
        self.read_at_ms
            .get_or_insert(now_ms.saturating_add(OBSERVE_DEBOUNCE_MS));
        // 確認の読み取りは最後の変化を基準にする。
        self.confirm_at_ms = Some(now_ms.saturating_add(OBSERVE_CONFIRM_MS));
        true
    }

    /// いま画面を読むべきなら `true`（その予定は消化される）。
    pub fn take_due(&mut self, now_ms: u64) -> bool {
        if self.read_at_ms.is_some_and(|at| now_ms >= at) {
            self.read_at_ms = None;
            return true;
        }
        if self.confirm_at_ms.is_some_and(|at| now_ms >= at) {
            self.confirm_at_ms = None;
            self.read_at_ms = None;
            return true;
        }
        false
    }

    /// 別の理由（ボタン押下・コマンド）で画面を読んだ。直近の予定はそれで足りる。
    /// 落ち着いた後の確認は残す。
    pub fn note_read(&mut self) {
        self.read_at_ms = None;
    }

    /// 読み取りの予定が残っているか。
    pub fn is_pending(&self) -> bool {
        self.read_at_ms.is_some() || self.confirm_at_ms.is_some()
    }
}

/// 失敗した処理をやり直すまでの待ち時間（5 秒から倍々、最大 5 分）。
///
/// 失敗するたびに毎周期（200ms）やり直すと、スレッド生成と警告ログが連発する。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetryBackoff {
    failures: u32,
    retry_at_ms: Option<u64>,
}

impl RetryBackoff {
    /// 最初の待ち時間（ms）。
    pub const FIRST_DELAY_MS: u64 = 5_000;
    /// 待ち時間の上限（ms）。
    pub const MAX_DELAY_MS: u64 = 300_000;

    /// いま試してよいか（失敗していない、または待ち時間が過ぎた）。
    pub fn ready(&self, now_ms: u64) -> bool {
        self.retry_at_ms.is_none_or(|at| now_ms >= at)
    }

    /// 失敗を記録し、次に試すまでの待ち時間（ms）を返す。
    pub fn failed(&mut self, now_ms: u64) -> u64 {
        let doubled = 1u64
            .checked_shl(self.failures)
            .and_then(|factor| Self::FIRST_DELAY_MS.checked_mul(factor));
        let delay = doubled
            .unwrap_or(Self::MAX_DELAY_MS)
            .min(Self::MAX_DELAY_MS);
        self.failures = self.failures.saturating_add(1);
        self.retry_at_ms = Some(now_ms.saturating_add(delay));
        delay
    }

    /// 成功した、または不要になった。次は待たずに試せる。
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Skydive 操作ヘルパーの操作口。
///
/// ワーカースレッド上の UI バックエンド（`HelperBackedSkydiveUi` を包むもの）が
/// 実装する。テストではモックが実装する。
pub trait HelperControl {
    /// 現在のヘルパー状態。
    fn helper_status(&self) -> HelperStatus;
    /// ヘルパーが接続済みか。
    fn is_helper_connected(&self) -> bool {
        matches!(self.helper_status(), HelperStatus::Connected { .. })
    }
    /// ヘルパーを有効化する（UAC 確認と接続待ちを伴う）。
    fn enable_helper(&mut self) -> HelperEnableOutcome;
    /// ヘルパーを切断する（Shutdown 送信＋切断）。
    fn disable_helper(&mut self);
}

impl<U: SkydiveUiBackend + HelperControl, S: ShortcutSender> RuntimeTarget
    for SkydiveController<U, S>
{
    fn execution_mode(&self) -> ExecutionMode {
        SkydiveController::execution_mode(self)
    }

    fn set_execution_mode(&mut self, mode: ExecutionMode) {
        SkydiveController::set_execution_mode(self, mode);
    }

    fn observe_report(&self) -> StateReport {
        self.observe()
    }

    fn last_observation(&self) -> Option<StateReport> {
        SkydiveController::last_observation(self)
    }

    fn take_confirmed_launch_listening(&mut self) -> Option<StateReport> {
        SkydiveController::take_confirmed_launch_listening(self)
    }

    fn intent_log_records(&self) -> &[IntentRecord] {
        self.intent_log()
    }

    fn set_launch_shortcut(&mut self, shortcut: Option<ShortcutSpec>) {
        SkydiveController::set_launch_shortcut(self, shortcut);
    }

    fn helper_status(&self) -> HelperStatus {
        self.ui().helper_status()
    }

    fn enable_helper(&mut self) -> HelperEnableOutcome {
        self.ui_mut().enable_helper()
    }

    fn disable_helper(&mut self) {
        self.ui_mut().disable_helper();
    }

    fn light_signal(&self) -> Option<LightSignal> {
        self.ui().light_signal()
    }
}

// ---------------------------------------------------------------------------
// 読み取り専用プローブ
// ---------------------------------------------------------------------------

/// 読み取り専用プローブの結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// 検出方法の状態。
    pub detection: DetectionStatusView,
    /// 対象デバイス（MI_04 / MI_06）が PnP 上に存在するか（未バインドでも存在すれば `true`）。
    pub target_present: bool,
}

/// 検出方法の読み取り専用プローブ。
pub trait DetectionProbe {
    /// 現在の状態を調べる。実装は読み取り専用であること。
    fn probe(&self) -> ProbeReport;
}

/// 常に「未確認」を返すプローブ（テスト・非 Windows 用）。
#[derive(Debug, Clone, Default)]
pub struct UnverifiedProbe;

impl DetectionProbe for UnverifiedProbe {
    fn probe(&self) -> ProbeReport {
        ProbeReport {
            detection: DetectionStatusView::default(),
            target_present: false,
        }
    }
}

/// Windows 向けの読み取り専用プローブ（`smb-diag` の HID 列挙と `smb-dji` の WinUSB
/// 状態確認のみを使う。ドライバー変更・デバイス書き込みは行わない）。
#[cfg(windows)]
#[derive(Debug, Clone, Default)]
pub struct WindowsDetectionProbe;

#[cfg(windows)]
impl WindowsDetectionProbe {
    /// 新しいプローブを作る。
    pub fn new() -> Self {
        Self
    }
}

#[cfg(windows)]
impl DetectionProbe for WindowsDetectionProbe {
    fn probe(&self) -> ProbeReport {
        use smb_dji::bulk::{probe_bulk_access, BulkAccessStatus};

        let hid = match smb_diag::hid::probe_hid() {
            Ok(collections) if collections.is_empty() => DetectionMethodStatus {
                method: DetectionMethod::Hid,
                state: DetectionState::NotPresent,
                detail: "DJI HID コレクションを検出しません（読み取り専用確認）".to_string(),
            },
            Ok(collections) => DetectionMethodStatus {
                method: DetectionMethod::Hid,
                state: DetectionState::Ready,
                detail: format!(
                    "DJI HID コレクション {} 件を検出（読み取り専用確認。ボタン動作の確認は別途）",
                    collections.len()
                ),
            },
            Err(err) => DetectionMethodStatus {
                method: DetectionMethod::Hid,
                state: DetectionState::Error,
                detail: format!("HID 列挙に失敗: {err}"),
            },
        };

        let (bulk, target_present) = match probe_bulk_access() {
            BulkAccessStatus::Ready(interface) => (
                DetectionMethodStatus {
                    method: DetectionMethod::WinUsbPassiveBulk,
                    state: DetectionState::Ready,
                    detail: format!(
                        "{} は WinUSB にバインド済み（パッシブ監視が可能）: {}",
                        interface.target.label(),
                        interface.device_instance_id
                    ),
                },
                true,
            ),
            BulkAccessStatus::DriverNotBound(guidance) => (
                DetectionMethodStatus {
                    method: DetectionMethod::WinUsbPassiveBulk,
                    state: DetectionState::NotBound,
                    detail: format!(
                        "MI_{:02} は WinUSB 未バインド（{} / {}）。ドライバーは変更しません",
                        guidance.target.interface_number(),
                        guidance.device_instance_id,
                        guidance.problem
                    ),
                },
                true,
            ),
            BulkAccessStatus::NoSupportedDevice => (
                DetectionMethodStatus {
                    method: DetectionMethod::WinUsbPassiveBulk,
                    state: DetectionState::NotPresent,
                    detail: "対象の DJI RX (2CA3:4015/4115/4011) を検出しません".to_string(),
                },
                false,
            ),
            BulkAccessStatus::EnumerationFailed(message) => (
                DetectionMethodStatus {
                    method: DetectionMethod::WinUsbPassiveBulk,
                    state: DetectionState::Error,
                    detail: message,
                },
                false,
            ),
        };

        ProbeReport {
            detection: DetectionStatusView { hid, bulk },
            target_present,
        }
    }
}

// ---------------------------------------------------------------------------
// コマンド
// ---------------------------------------------------------------------------

/// UI からワーカーへ送るコマンド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeCommand {
    /// 受信機アダプタがイベントを積んだので、次の周期を待たずに取り込む。
    Wake,
    /// Dry-Run モードを設定する。
    SetDryRun(bool),
    /// Dry-Run モードを反転する。
    ToggleDryRun,
    /// 確認済み TX の操作モードを設定する。
    SetTxMode {
        /// 対象スロット。
        slot: TxSlot,
        /// 設定するモード。
        mode: TxMode,
    },
    /// 確認済み TX の操作モードを反転する。
    ToggleTxMode {
        /// 対象スロット。
        slot: TxSlot,
    },
    /// 確認済み TX の表示名を設定する（空文字や `None` で既定名に戻す）。
    SetTxDisplayName {
        /// 対象スロット。
        slot: TxSlot,
        /// ユーザーが付けた任意の名前。
        name: Option<String>,
    },
    /// 曖昧な TX を再確認し、手動登録する。
    ReconfirmAndRegister {
        /// 対象スロット。
        slot: TxSlot,
    },
    /// 手動登録を解除する。
    ClearBinding {
        /// 対象スロット。
        slot: TxSlot,
    },
    /// Skydive 起動ショートカットを設定する（空文字で未設定に戻す）。
    SetLaunchShortcut {
        /// ユーザーが入力したショートカット表記（例 "Ctrl+Shift+S"）。
        shortcut: String,
    },
    /// 二連続押下の判定窓（ms）を設定する（150..=800 に正規化）。
    SetDoubleTapWindowMs {
        /// 判定窓（ms）。
        ms: u16,
    },
    /// 下部リンクボタンの二連続押下を実機で確認済みかどうかを設定する。
    SetDoublePressVerified(bool),
    /// 下部リンクボタンの二連続押下の実機確認状態を反転する。
    ToggleDoublePressVerified,
    /// スマート1回押し（タスク実行中の下側単押しで Stop Skydive）を設定する。
    SetSmartSinglePress(bool),
    /// スマート1回押しの ON/OFF を反転する。
    ToggleSmartSinglePress,
    /// Skydive タスク停止（マイク停止とは別操作）。
    StopSkydiveTask,
    /// 自動起動を明示的に設定する（ユーザー操作のみ）。
    SetAutostart(bool),
    /// 自動起動を明示的に反転する（ユーザー操作のみ）。
    ToggleAutostart,
    /// 匿名診断レポートを書き出す。`destination` が `None` なら標準ディレクトリへ。
    ExportDiagnostics {
        /// 保存先（`None` は標準ディレクトリ）。
        destination: Option<PathBuf>,
    },
    /// スリープ移行前を通知する（待機中のジェスチャーを即時キャンセル）。
    PowerSuspend,
    /// スリープ復帰を通知する（Listen-Guard へ安全通知）。
    PowerResume,
    /// デバイス構成変化を通知する。
    DeviceChanged,
    /// 設定ファイルを再読み込みする。
    ReloadConfig,
    /// 表示モードを設定する。
    SetDiagnosticMode(DiagnosticMode),
    /// Listen-Guard 警告を確認済みとして閉じる（「停止未確認」の赤い警告も確認済みにする）。
    DismissGuardWarning,
    /// 「下ボタンを押して許可」を始める。接続中の受信機 1 台について、次の実際の
    /// 下ボタン押下を許可の証拠として待つ（その押下では Skydive を操作しない）。
    BeginPressToConsent,
    /// 「下ボタンを押して許可」の待機を取り消す。
    CancelPressToConsent,
    /// 許可済みの受信機の「下ボタンで Skydive を操作」を ON/OFF する（許可は作らない）。
    SetReceiverButtonControl(bool),
    /// 接続中の受信機の許可を取り消す（再び使うには下ボタンでの許可が必要）。
    RevokeReceiverConsent,
    /// PC 側の聞き取り上限時間（分）を設定する。`None` または 0 で無効。
    SetMaxListeningMinutes(Option<u32>),
    /// Skydive 状態を今すぐ再観測する。
    RefreshSkydive,
    /// Skydive 操作ヘルパー（極小昇格ヘルパー）を有効化する。
    ///
    /// UAC 確認と接続待ちはワーカースレッド上で行い、UI スレッドは固めない。
    EnableSkydiveHelper,
    /// Skydive 操作ヘルパーを切断する（Shutdown 送信＋切断）。
    DisableSkydiveHelper,
    /// アプリ終了の安全通知（Listen-Guard 停止試行・設定保存）を行ってワーカーを終了する。
    Shutdown,
}

// ---------------------------------------------------------------------------
// ワーカー設定
// ---------------------------------------------------------------------------

/// ワーカー起動時のオプション。
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    /// 読み込んだ設定。
    pub config: AppConfig,
    /// 設定ファイルの保存先パス。
    pub config_path: PathBuf,
    /// 自動起動の実状態（起動時は読み取るだけ）。
    pub autostart_enabled: bool,
    /// Dry-Run モードで開始するか。
    pub dry_run: bool,
    /// 表示モード。
    pub diagnostic_mode: DiagnosticMode,
    /// 起動時にログへ出す補足メッセージ（実機アダプタ初期化の失敗など）。
    pub startup_notice: Option<String>,
}

impl WorkerOptions {
    /// 既定の保存先パスを使うオプション。
    pub fn with_default_path(config: AppConfig) -> Self {
        Self {
            config,
            config_path: storage::default_config_path(),
            autostart_enabled: false,
            dry_run: false,
            diagnostic_mode: DiagnosticMode::Normal,
            startup_notice: None,
        }
    }
}

// ---------------------------------------------------------------------------
// 匿名診断レポート
// ---------------------------------------------------------------------------

/// 匿名診断レポート（赤塗り済み・音声なし JSON）を書き出す。
///
/// `destination` が `Some` ならそのパスへ、`None` なら
/// `%LOCALAPPDATA%\SkydiveMicBridge\diagnostics\smb-app-diagnostics-<秒>.json` へ
/// 原子的に書き込む。レポートは読み取り専用プローブのみで構成され、音声は含まない。
pub fn export_diagnostics(destination: Option<&Path>) -> Result<PathBuf, String> {
    let json = smb_diag::report::build_redacted_report_json_for("smb-app")?;
    let path = match destination {
        Some(path) => path.to_path_buf(),
        None => {
            let seconds = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            storage::default_diagnostics_dir().join(format!("smb-app-diagnostics-{seconds}.json"))
        }
    };
    storage::atomic_write(&path, json.as_bytes())
        .map_err(|err| format!("診断レポートの書き込みに失敗しました: {err}"))?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// ワーカー本体
// ---------------------------------------------------------------------------

/// バックグラウンド監視ワーカー。
pub struct RuntimeWorker<A: ReceiverAdapter, T: RuntimeTarget, P: DetectionProbe> {
    engine: BridgeEngine<T, A>,
    probe: P,
    autostart: Box<dyn AutoStartBackend + Send>,
    config_path: PathBuf,
    dry_run: bool,
    diagnostic_mode: DiagnosticMode,
    autostart_enabled: bool,
    connected_rx: Vec<String>,
    /// 手動登録が自動解除された回数（UI のバルーン通知用）。
    binding_revocations: u64,
    press_seq: u64,
    press_tx: Option<TxId>,
    skydive_report: StateReport,
    last_result: Option<ActionResultView>,
    intents_seen: usize,
    guard_warning: Option<GuardWarningView>,
    /// 直近のボタン押下に対するフィードバック（何もしなかった理由を含む）。
    last_feedback: Option<PressFeedback>,
    detection: DetectionStatusView,
    target_present: Option<bool>,
    log: LogRing,
    started: Instant,
    /// 軽量信号（持たない対象では状態そのもの）を最後に確認した時刻（起動からの ms）。
    last_observe_ms: Option<u64>,
    /// Skydive の画面を読む予定（軽量信号が変化したときだけ入る）。
    observe_schedule: ObserveSchedule,
    /// Skydive の画面を読んだ回数（診断・テスト用）。
    skydive_reads: u64,
    /// 画面が切り替わりの途中のときの読み直し予定: (打ち切る時刻, 次に読む時刻)。
    transition: Option<(u64, u64)>,
    /// 切り替わりの途中、表示に保っている直前の確定状態と、判定できなくなった時刻。
    /// [`TRANSITION_GRACE_MS`] を過ぎたら使わない（表示専用。判定には使わない）。
    held_display: Option<(StateReport, u64)>,
    /// 起動ショートカット経由で聞き取り開始を確認した直後だけの表示保護。
    /// 停止ボタンしか根拠がない一時的な作業判定と、それに続く非 UIPI `Unknown`
    /// だけを確認済み `Listening` の表示で覆う（表示専用。判定・Guard には使わない）。
    launch_display_hold: Option<LaunchDisplayHold>,
    /// 表示の猶予を測る時計（起動からの ms。周回と読み取りのたびに進む）。
    display_clock_ms: u64,
    /// 実機ライブアダプタと共有する DJI 音量＋抑止ゲート（モック・自己チェックは `None`）。
    volume_gate: Option<Arc<VolumeSuppressionGate>>,
    /// 直前にログへ反映した抑止統計（差分ログ用）。
    last_volume_stats: VolumeSuppressionStats,
    /// 稼働中だけ設置する `WH_KEYBOARD_LL` フック（実機ライブかつ Skydive を操作できる間だけ）。
    #[cfg(windows)]
    volume_hook: Option<VolumeUpHook>,
    /// 終了処理中はフックを再設置しない。
    #[cfg(windows)]
    shutting_down: bool,
    /// フック設置に失敗したとき、やり直すまでの待ち時間。
    #[cfg(windows)]
    hook_backoff: RetryBackoff,
    /// Skydive 操作ヘルパーの有効化（UAC 確認・接続待ち）の実行中か。
    helper_phase: HelperPhase,
    /// 直近のヘルパー有効化の結果メッセージ（未接続時に案内として表示する）。
    helper_notice: Option<String>,
}

/// 起動ショートカット経由の聞き取り開始が確認された直後だけの表示保護状態。
///
/// 表示専用であり、観測値（`skydive_report`）・Listen-Guard・次の押下判定には
/// 一切影響しない。期限（`until_ms`）は固定で延長しない。
struct LaunchDisplayHold {
    /// 起動確認時に実際に観測した `Listening` レポート。
    report: StateReport,
    /// この表示保護を打ち切る時刻（起動からの ms、延長しない）。
    until_ms: u64,
    /// 弱判定や非 UIPI `Unknown` を表示保護している間、軽量信号が変わらなくても
    /// 落ち着きを確認するための次の再読時刻（起動からの ms）。
    next_reread_ms: Option<u64>,
}

/// Skydive 操作ヘルパーの有効化処理の段階。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum HelperPhase {
    /// 通常。
    #[default]
    Idle,
    /// 有効化処理（UAC 確認・接続待ち）の最中。
    Starting,
}

impl<A: ReceiverAdapter, T: RuntimeTarget, P: DetectionProbe> RuntimeWorker<A, T, P> {
    /// ワーカーを作る。ここで読み取り専用プローブと Skydive 状態の初回観測を行う。
    pub fn new(
        adapter: A,
        target: T,
        probe: P,
        mut autostart: Box<dyn AutoStartBackend + Send>,
        options: WorkerOptions,
    ) -> Self {
        // 実機ライブアダプタだけが共有ゲートを公開する。モック・自己チェック・
        // ドライランのアダプタは `None` なので、フックは一切設置されない。
        let volume_gate = adapter.volume_suppression_gate();
        let mut log = LogRing::default();
        let started = Instant::now();
        // 操作の ON/OFF は「下ボタンで Skydive を操作」だけ。古い設定ファイルに
        // `master_enabled: false` が残っていても、操作できない状態に閉じ込めない。
        // 許可のない受信機の押下は、これとは無関係に何も操作しない（fail-closed）。
        let mut options = options;
        options.config.master_enabled = true;
        let mut worker = Self {
            engine: BridgeEngine::new(adapter, target, options.config)
                .with_short_press_verifier(is_dji_short_press_rx_instance),
            probe,
            autostart: {
                // 起動時は現在状態を読むだけ。書かない。
                let _ = &mut autostart;
                autostart
            },
            config_path: options.config_path,
            dry_run: options.dry_run,
            diagnostic_mode: options.diagnostic_mode,
            autostart_enabled: options.autostart_enabled,
            connected_rx: Vec::new(),
            binding_revocations: 0,
            press_seq: 0,
            press_tx: None,
            skydive_report: StateReport::unreadable("まだ観測していません"),
            last_result: None,
            intents_seen: 0,
            guard_warning: None,
            last_feedback: None,
            detection: DetectionStatusView::default(),
            target_present: None,
            log: LogRing::default(),
            started,
            last_observe_ms: None,
            observe_schedule: ObserveSchedule::default(),
            skydive_reads: 0,
            transition: None,
            held_display: None,
            launch_display_hold: None,
            display_clock_ms: 0,
            volume_gate,
            last_volume_stats: VolumeSuppressionStats::default(),
            #[cfg(windows)]
            volume_hook: None,
            #[cfg(windows)]
            shutting_down: false,
            #[cfg(windows)]
            hook_backoff: RetryBackoff::default(),
            helper_phase: HelperPhase::Idle,
            helper_notice: None,
        };
        // 起動時のドライランをターゲットへ反映する。
        worker
            .engine
            .target_mut()
            .set_execution_mode(if worker.dry_run {
                ExecutionMode::DryRun
            } else {
                ExecutionMode::Live
            });
        log.push(LogEntry::info(
            worker.now_ms(),
            "起動: 読み取り専用プローブを実行します（ドライバーは変更しません。オーディオ設定・既定マイクも変更しません）",
        ));
        if let Some(notice) = options.startup_notice {
            log.push(LogEntry::warning(worker.now_ms(), notice));
        }
        // 二連続押下は実機で確認済みと設定されたときだけ有効にする（既定は無効）。
        let double_press_verified = worker.engine.config().double_press_verified;
        let _ = worker.engine.set_capability(
            Capability::LowerDoublePress,
            if double_press_verified {
                SupportState::Verified
            } else {
                SupportState::Unverified
            },
        );
        worker.log = log;
        let startup_shortcut = worker.engine.config().skydive_launch_shortcut.clone();
        worker.apply_launch_shortcut(startup_shortcut.as_deref());
        worker.refresh_detection(false, "起動時プローブ");
        worker.refresh_skydive_now();
        worker.refresh_volume_suppression();
        worker
    }

    /// 現在のスナップショットを組み立てる。
    pub fn snapshot(&self) -> DashboardSnapshot {
        let mut snapshot =
            build_snapshot(self.snapshot_facts(self.log.to_vec(), self.now_ms(), false));
        snapshot.rx_count = self.connected_rx.len();
        snapshot.binding_revocations = self.binding_revocations;
        snapshot.press_seq = self.press_seq;
        snapshot.press_tx = self.press_tx.clone();
        snapshot
    }

    /// 画面に出る内容が前回と同じかどうかを判定するための値。
    ///
    /// スナップショットの材料そのもの（ログは内容ではなく追加番号で、残り時間は画面に
    /// 出る秒単位で持つ）なので、これが同じなら組み立てたスナップショットも同じ表示になる。
    /// ログ全件の複製とスナップショットの組み立ては、これが変わったときだけ行えばよい。
    pub fn publish_key(&self) -> PublishKey {
        PublishKey {
            facts: self.snapshot_facts(Vec::new(), 0, true),
            log_revision: self.log.revision(),
            rx_count: self.connected_rx.len(),
            binding_revocations: self.binding_revocations,
            press_seq: self.press_seq,
            press_tx: self.press_tx.clone(),
        }
    }

    /// スナップショットの材料を集める。`whole_seconds` が `true` なら、残り時間を
    /// 画面に出る秒単位へ切り上げる（比較用）。
    fn snapshot_facts(
        &self,
        log: Vec<LogEntry>,
        now_ms: u64,
        whole_seconds: bool,
    ) -> SnapshotFacts {
        let mut control = self.control_facts();
        if whole_seconds {
            control.consent_pending_remaining_ms =
                shown_seconds_ms(control.consent_pending_remaining_ms);
            control.listening_remaining_ms = shown_seconds_ms(control.listening_remaining_ms);
        }
        let receiver = self.connected_rx.first().map(|rx_id| ReceiverFacts {
            instance_id: rx_id.clone(),
            model: self
                .engine
                .receiver_info(rx_id)
                .map(|info| info.model)
                .unwrap_or(ReceiverModel::Unknown),
        });
        let audio_routing = receiver
            .as_ref()
            .and_then(|rx| self.engine.audio_routing(&rx.instance_id));
        SnapshotFacts {
            config: self.engine.config().clone(),
            dry_run: self.dry_run,
            diagnostic_mode: self.diagnostic_mode,
            receiver,
            audio_routing,
            observations: self.engine.observations().to_vec(),
            attributions: self.engine.attributions().to_vec(),
            rx_manual_binding: self.rx_manual_binding_facts(),
            rx_manual_registration_available: self.connected_rx.len() == 1
                && self.engine.observations().is_empty()
                && self
                    .engine
                    .rx_manual_binding(&self.connected_rx[0])
                    .is_none(),
            skydive: self.displayed_skydive().clone(),
            skydive_helper: self.helper_view(),
            last_result: self.last_result.clone(),
            guard_warning: self.guard_warning.clone(),
            detection: self.detection.clone(),
            autostart_enabled: self.autostart_enabled,
            config_path: self.config_path.display().to_string(),
            capabilities: *self.engine.capabilities(),
            log,
            now_ms,
            control,
        }
    }

    /// Skydive の画面を読んだ回数（待機中に増えないことの確認用）。
    pub fn skydive_reads(&self) -> u64 {
        self.skydive_reads
    }

    /// 直近に実際に読み取った Skydive の状態（表示の猶予を挟まない）。
    pub fn observed_skydive(&self) -> &StateReport {
        &self.skydive_report
    }

    fn is_launch_hold_shielded(report: &StateReport) -> bool {
        report.is_stop_only_task()
            || (report.state == smb_core::target::SkydiveState::Unknown
                && !report.detail.uipi_blocked)
    }

    fn launch_hold_is_shielding(&self) -> bool {
        Self::is_launch_hold_shielded(&self.skydive_report)
    }

    /// 画面に出す Skydive の状態。
    ///
    /// 確定していた状態の直後に、権限の問題ではない「判定できない」が来た場合は、
    /// [`TRANSITION_GRACE_MS`] の間だけ直前の確定状態を出し続ける（切り替わりの
    /// 一瞬で表示が点滅しないように）。また、起動ショートカット経由で聞き取り開始を
    /// 確認した直後の [`TRANSITION_GRACE_MS`] 間に限り、停止ボタンしか根拠がない
    /// 一時的な作業判定やそれに続く非 UIPI `Unknown` も確認済み `Listening` で覆う。
    /// それ以外は読み取った状態そのもの。操作の判定はここを通らない。
    fn displayed_skydive(&self) -> &StateReport {
        if let Some(hold) = &self.launch_display_hold {
            if self.display_clock_ms < hold.until_ms && self.launch_hold_is_shielding() {
                return &hold.report;
            }
        }
        match &self.held_display {
            Some((held, since))
                if self.display_clock_ms.saturating_sub(*since) < TRANSITION_GRACE_MS =>
            {
                held
            }
            _ => &self.skydive_report,
        }
    }

    /// いま画面へ出す Skydive 操作ヘルパーの状態。
    ///
    /// 有効化処理（UAC 確認・接続待ち）の最中は「確認中」、通常は
    /// バックエンドのヘルパー状態に、未接続時の直近の結果案内を添える。
    fn helper_view(&self) -> SkydiveHelperView {
        match self.helper_phase {
            HelperPhase::Starting => SkydiveHelperView::starting(),
            HelperPhase::Idle => {
                SkydiveHelperView::from_status(&self.engine.target().helper_status())
                    .with_detail(self.helper_notice.as_deref())
            }
        }
    }

    /// UIPI 権限ブロック中で、かつヘルパー未接続のため「管理者の確認が必要」か。
    fn skydive_permission_required(&self) -> bool {
        self.skydive_report.detail.uipi_blocked && !self.helper_view().is_connected()
    }

    /// コマンド実行の前に UI へ知らせるべき状態変化があれば、先にスナップショットを返す。
    ///
    /// Skydive 操作ヘルパーの有効化は UAC 確認と接続待ちでワーカーが止まるため、
    /// 「確認中」を先に公開してから実行する（UI スレッドは固めない）。
    pub fn begin_command(&mut self, command: &RuntimeCommand) -> Option<DashboardSnapshot> {
        if matches!(command, RuntimeCommand::EnableSkydiveHelper)
            && self.helper_phase == HelperPhase::Idle
        {
            self.helper_phase = HelperPhase::Starting;
            return Some(self.snapshot());
        }
        None
    }

    /// 「いま下ボタンを押したらどうなるか」の材料をエンジンから読み取る。
    fn control_facts(&self) -> ControlFacts {
        let now = self.now_ms();
        ControlFacts {
            readiness: self.engine.press_readiness(),
            stop_unconfirmed: self.engine.stop_unconfirmed(),
            last_feedback: self.last_feedback.clone(),
            consent_pending_remaining_ms: self
                .engine
                .press_to_consent_pending()
                .map(|pending| pending.deadline_ms.saturating_sub(now)),
            listening_remaining_ms: self.engine.listening_time_remaining_ms(),
            telemetry: self
                .connected_rx
                .first()
                .map(|rx_id| self.engine.tx_telemetry_for_rx(rx_id))
                .unwrap_or_default(),
        }
    }

    /// RX 単位の手動登録を画面向けの事実へ変換する（TX 観測がない HID 単体運用時のみ）。
    fn rx_manual_binding_facts(&self) -> Option<RxManualBindingFacts> {
        if self.connected_rx.len() != 1 {
            return None;
        }
        let rx_id = self.connected_rx.first()?;
        let tx_id = self.engine.rx_manual_binding(rx_id)?;
        let label = match &tx_id {
            TxId::ManualBinding(raw) => raw
                .strip_prefix(&format!("{rx_id}:"))
                .unwrap_or(raw)
                .to_string(),
            TxId::HardwareSerial(_) | TxId::ReceiverScope(_) => return None,
        };
        Some(RxManualBindingFacts {
            rx_instance_id: rx_id.clone(),
            label,
            tx_id,
        })
    }

    /// エンジンへの参照（テスト・自己チェック用）。
    pub fn engine(&self) -> &BridgeEngine<T, A> {
        &self.engine
    }

    /// エンジンへの可変参照（テストで能力設定やモックアダプタ操作に使う）。
    pub fn engine_mut(&mut self) -> &mut BridgeEngine<T, A> {
        &mut self.engine
    }

    /// 現在のログ。
    pub fn log_ring(&self) -> &LogRing {
        &self.log
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn push_log(&mut self, warning: bool, message: impl Into<String>) {
        let entry = if warning {
            LogEntry::warning(self.now_ms(), message)
        } else {
            LogEntry::info(self.now_ms(), message)
        };
        self.log.push(entry);
    }

    fn persist_config(&mut self) {
        let config = self.engine.config().clone();
        if let Err(err) = storage::save_config(&self.config_path, &config) {
            self.push_log(true, err);
        }
    }

    fn refresh_detection(&mut self, notify_engine_on_presence_change: bool, reason: &str) {
        let report = self.probe.probe();
        let previous = self.target_present;
        // 追加はアダプタが接続を通知するため、抜去（あり→なし）だけを扱う。
        let removed = previous == Some(true) && !report.target_present;
        self.detection = report.detection;
        self.target_present = Some(report.target_present);
        for line in self.detection.lines() {
            self.push_log(false, format!("{reason}: {line}"));
        }
        if notify_engine_on_presence_change && removed {
            // 受信機の存在が変わったときだけ、安全なリセット（スリープ復帰相当）を通知する。
            self.push_log(
                false,
                "デバイス構成の変化を検知しました。Listen-Guard に安全通知します（アプリ所有の聞き取りのみ停止試行）",
            );
            self.reset_topology();
        }
    }

    /// 接続構成を破棄し、開いている受信機をアダプタに再通知させる.
    fn reset_topology(&mut self) {
        self.connected_rx.clear();
        let events = self.engine.on_sleep_resume();
        self.process_events(events);
        self.engine.adapter_mut().rescan();
        // 再通知はその場で取り込む。再同期のための擬似切断が出す「操作なし」は、
        // 直前の安全通知と重複し誤った「RX 切断」警告になるため扱わない。
        let events: Vec<EngineEvent> = self
            .engine
            .poll()
            .into_iter()
            .filter(|event| !matches!(event, EngineEvent::Guard(GuardEvent::NoOp { .. })))
            .collect();
        self.process_events(events);
    }

    fn refresh_skydive_now(&mut self) {
        self.refresh_skydive_at(self.now_ms());
    }

    /// Skydive の画面を読んで状態を更新する（`now_ms` は起動からの経過 ms）。
    fn refresh_skydive_at(&mut self, now_ms: u64) {
        let report = self.engine.target().observe_report();
        self.apply_skydive_report_at(report, now_ms);
    }

    fn apply_skydive_report_at(&mut self, report: StateReport, now_ms: u64) {
        let previous = std::mem::replace(&mut self.skydive_report, report);
        // 表示の猶予: 確定状態 → 権限以外の理由で判定不能、になった瞬間から数える。
        // 確定状態に戻ったとき・権限で読めないとき・確定状態を一度も見ていないときは
        // 猶予なし（そのまま表示する）。
        self.display_clock_ms = self.display_clock_ms.max(now_ms);
        let unknown = self.skydive_report.state == smb_core::target::SkydiveState::Unknown;

        let mut handled_by_launch_hold = false;
        if let Some(hold) = &mut self.launch_display_hold {
            if self.display_clock_ms >= hold.until_ms {
                self.launch_display_hold = None;
            } else if Self::is_launch_hold_shielded(&self.skydive_report) {
                // 起動直後の弱い作業判定（停止ボタンのみ）や、それに続く非 UIPI
                // Unknown は表示だけ確認済み Listening に保つ。期限は延長しない。
                let next = self
                    .display_clock_ms
                    .saturating_add(TRANSITION_REREAD_INTERVAL_MS)
                    .min(hold.until_ms);
                hold.next_reread_ms = Some(next);
                self.held_display = None;
                handled_by_launch_hold = true;
            } else if self.skydive_report.state == smb_core::target::SkydiveState::Listening {
                // 実状態が Listening に落ち着いている間は追加再読を行わない。
                // 同じ 2.5 秒窓の途中で一時的に弱判定へ揺れた場合だけ再保護できるよう
                // 固定期限の枠は残す（期限切れ時の追加再読もしない）。
                hold.report = self.skydive_report.clone();
                hold.next_reread_ms = None;
                self.held_display = None;
                handled_by_launch_hold = true;
            } else {
                // 明示作業（OtherTask）・Idle/NotRunning（Off）・UIPI ブロックは
                // 即座に表示保護を解除して実状態を表示する。
                self.launch_display_hold = None;
            }
        }

        if !handled_by_launch_hold {
            if !unknown || self.skydive_report.detail.uipi_blocked {
                self.held_display = None;
            } else if self.held_display.is_none()
                && previous.state != smb_core::target::SkydiveState::Unknown
                && !previous.is_stop_only_task()
            {
                self.held_display = Some((previous, self.display_clock_ms));
            }
        }
        self.skydive_reads = self.skydive_reads.saturating_add(1);
        self.last_observe_ms = Some(now_ms);
        self.observe_schedule.note_read();
        // 読めるのに状態を判定できないのは、画面が切り替わりの途中（例: 「Starting
        // voice…」）。この間は軽量信号が変わらないまま表示だけが変わることがあるので、
        // 落ち着くまで 1 秒おきに読み直す（上限つき。権限で読めない場合は対象外）。
        let in_transition = self.skydive_report.state == smb_core::target::SkydiveState::Unknown
            && !self.skydive_report.detail.uipi_blocked;
        self.transition = match (in_transition, self.transition) {
            (false, _) => None,
            (true, Some((until, _))) => Some((until, now_ms + TRANSITION_REREAD_INTERVAL_MS)),
            (true, None) => Some((
                now_ms + TRANSITION_FOLLOW_MS,
                now_ms + TRANSITION_REREAD_INTERVAL_MS,
            )),
        };
        // 観測できた聞き取り状態を Listen-Guard に伝える。聞き取りが止まっていると
        // 確認できたら、アプリ所有の記録と「停止未確認」の警告を解除する（これにより、
        // 上限時間が後からユーザーが手で始めた聞き取りを止めることはない）。
        let listening = self.skydive_report.state.listening_state();
        if let Some(event) = self.engine.note_listening_observed(listening) {
            self.process_event(event);
        }
    }

    fn observe_due(&self, now_ms: u64) -> bool {
        match self.last_observe_ms {
            Some(at) => now_ms.saturating_sub(at) >= SKYDIVE_OBSERVE_INTERVAL_MS,
            None => true,
        }
    }

    /// Skydive の定期確認。軽量信号だけを確認し、変化したときに限って画面を読む。
    ///
    /// 軽量信号を持たない対象（テスト用のモック等）は、従来どおりこの間隔で状態を読む。
    fn observe_skydive(&mut self, now_ms: u64) {
        let now_ms = now_ms.max(self.display_clock_ms);
        if self.observe_due(now_ms) {
            match self.engine.target().light_signal() {
                Some(signal) => {
                    self.last_observe_ms = Some(now_ms);
                    let helper_connected = matches!(
                        self.engine.target().helper_status(),
                        HelperStatus::Connected { .. }
                    );
                    if self.observe_schedule.note_signal(
                        now_ms,
                        ObserveTrigger {
                            signal,
                            helper_connected,
                        },
                    ) {
                        // 新しい変化から有限の追跡時間を取り直す。
                        self.transition = None;
                    }
                }
                None => {
                    self.refresh_skydive_at(now_ms);
                    return;
                }
            }
        }
        if self.observe_schedule.take_due(now_ms) {
            self.refresh_skydive_at(now_ms);
        }
        if let Some(hold) = &self.launch_display_hold {
            if now_ms >= hold.until_ms {
                let needs_final_read = self.launch_hold_is_shielding();
                self.launch_display_hold = None;
                if needs_final_read {
                    self.refresh_skydive_at(now_ms);
                }
            } else if hold.next_reread_ms.is_some_and(|next| now_ms >= next) {
                self.refresh_skydive_at(now_ms);
            }
        }
        if let Some((until, next)) = self.transition {
            if now_ms >= until {
                // 落ち着かなかった。次の変化・操作までは読まない。
                self.transition = None;
            } else if now_ms >= next {
                self.refresh_skydive_at(now_ms);
            }
        }
    }

    /// 1 回分の周回処理（イベント取り込み・意図ログ回収・定期観測）。
    pub fn tick(&mut self) {
        self.tick_at(self.now_ms());
    }

    /// [`RuntimeWorker::tick`] を、指定した時刻（起動からの経過 ms）として行う。
    pub fn tick_at(&mut self, now: u64) {
        // 表示の猶予が切れたことは、この時計が進むことで公開側（変化の判定）に伝わる。
        self.display_clock_ms = self.display_clock_ms.max(now);
        let events = self.engine.tick(now);
        self.process_events(events);
        let events = self.engine.poll();
        self.process_events(events);
        self.collect_intents_at(now);
        self.observe_skydive(now);
        // 接続構成・帰属・モードの変化に追従して抑止ゲートのポリシーを更新し、
        // フックの設置/解除と順序・抑止の統計ログを反映する。
        self.refresh_volume_suppression();
    }

    /// 編集後の設定をエンジンへ反映する（再読み込み時）。
    fn apply_config(&mut self, config: AppConfig) {
        let mut normalized = config;
        normalized.normalize();

        // ファイルの `master_enabled` は読まない（このアプリでは常に有効。
        // [`RuntimeWorker::new`] を参照）。
        // `suppress_dji_volume_up` もユーザー設定にしない。下ボタンで Skydive を
        // 操作できる間（受信機接続済み＋下ボタン許可済み＋操作 ON）は、設定なしで
        // 常に自動抑止する。古い config.json に false が残っていてもここで true に戻す。
        normalized.suppress_dji_volume_up = true;
        self.engine
            .set_double_tap_window_ms(normalized.double_tap_window_ms);
        self.engine
            .set_launch_shortcut_text(normalized.skydive_launch_shortcut.clone());
        // スマート1回押し（既定 ON）と自動の音量アップ抑止を反映する。
        self.engine
            .set_smart_single_press(normalized.smart_single_press);
        self.engine
            .set_suppress_dji_volume_up(normalized.suppress_dji_volume_up);
        // 聞き取りの上限時間（分。None で無効）を反映する。
        self.engine
            .set_max_listening_minutes(normalized.max_listening_minutes);
        // 受信機単位の許可: 再読み込みでは、ファイルに書かれている受信機の ON/OFF だけを
        // 反映する。ファイルに無い（古い版が保存した・壊れて既定値に戻った等）ことを理由に
        // 許可を取り消すことはしない（取り消しはユーザーの明示操作だけ）。許可の新規作成も
        // 実際の下ボタン押下（Press-to-Consent）でしか行わない。
        let known_keys: Vec<String> = self
            .engine
            .config()
            .receiver_consents
            .keys()
            .cloned()
            .collect();
        for key in known_keys {
            if let Some(consent) = normalized.receiver_consents.get(&key) {
                let events = self
                    .engine
                    .set_receiver_button_control(&key, consent.button_control);
                self.process_events(events);
            }
        }
        if normalized
            .receiver_consents
            .keys()
            .any(|key| !self.engine.config().receiver_consents.contains_key(key))
        {
            self.push_log(
                true,
                "設定ファイルにある未許可の受信機の許可は反映しません（許可は下ボタンを実際に押して行ってください）",
            );
        }
        // 二連続押下の実機確認状態を設定と能力へ反映する（未確認に戻すと保留分も取消）。
        let events = self
            .engine
            .set_double_press_verified(normalized.double_press_verified);
        self.process_events(events);

        // 確認済み TX のモードを反映する。
        let tx_ids: Vec<TxId> = self
            .engine
            .attributions()
            .iter()
            .filter_map(|attribution| match attribution {
                smb_core::identity::TxAttribution::Verified { tx_id, .. } => Some(tx_id.clone()),
                _ => None,
            })
            .collect();
        for tx_id in tx_ids {
            // 受信機単位の許可は上で反映済み（TX 個体のプロファイルは使わない）。
            if tx_id.is_receiver_scope() {
                continue;
            }
            let mode = normalized.tx_mode(&tx_id);
            if self.engine.config().tx_mode(&tx_id) != mode {
                let events = self.engine.set_tx_mode(&tx_id, mode);
                self.process_events(events);
            }
        }

        // 起動ショートカットを反映する（未設定・不正はそのまま/未設定として扱う）。
        self.apply_launch_shortcut(normalized.skydive_launch_shortcut.as_deref());

        // 設定反映直後に抑止ゲートのポリシーとフック状態をそろえる。
        self.refresh_volume_suppression();
    }

    fn apply_launch_shortcut(&mut self, raw: Option<&str>) {
        let shortcut = match raw.map(str::trim) {
            None | Some("") => Ok(None),
            Some(text) => ShortcutSpec::parse(text).map(Some),
        };
        match shortcut {
            Ok(parsed) => self.engine.target_mut().set_launch_shortcut(parsed),
            Err(err) => self.push_log(
                true,
                format!("起動ショートカットの設定値が不正なため反映しません: {err}"),
            ),
        }
    }

    /// DJI 音量＋抑止ゲートのポリシー更新・フック設置/解除・統計ログをまとめて行う.
    ///
    /// - ゲートのポリシー: `suppress_dji_volume_up`（設定項目ではなく常に true）&&
    ///   「下ボタンで Skydive を操作」が ON で、押下が現在の接続構成で有効に処理される
    ///   (fail-closed)。
    /// - `WH_KEYBOARD_LL` フック: 実機ライブアダプタが共有ゲートを公開していて、
    ///   かつ上と同じ条件のときだけ設置する。下ボタンで Skydive を操作できない
    ///   とき（操作 OFF・未許可・受信機未接続）と終了時は必ず `UnhookWindowsHookEx`
    ///   で解除する。操作できない間はフックが存在しないので、音量＋は普段どおり上がる。
    fn refresh_volume_suppression(&mut self) {
        let Some(gate) = self.volume_gate.clone() else {
            return;
        };
        let suppress = self.engine.config().suppress_dji_volume_up;
        let master = self.engine.config().master_enabled;
        let skydive_effective = self.engine.skydive_volume_suppression_effective();
        gate.set_policy(suppress, master, skydive_effective);

        #[cfg(windows)]
        {
            if self.shutting_down {
                self.stop_volume_hook();
                self.log_volume_suppression_stats(&gate);
                return;
            }
            let should_hook = suppress && master && skydive_effective;
            let now_ms = self.now_ms();
            if !should_hook {
                // 不要になったら、次に ON にしたときは待たずに設置を試す。
                self.hook_backoff.reset();
            }
            if should_hook && self.volume_hook.is_none() {
                // 設置に失敗した後は、待ち時間が過ぎるまでやり直さない
                // （毎周期のスレッド生成と警告ログの連発を防ぐ）。
                if self.hook_backoff.ready(now_ms) {
                    match VolumeUpHook::start(Arc::clone(&gate)) {
                        Ok(hook) => {
                            self.volume_hook = Some(hook);
                            self.hook_backoff.reset();
                            self.push_log(
                                false,
                                "音量アップの自動抑止フックを設置しました（WH_KEYBOARD_LL: VK_VOLUME_UP の押下のみ判定し、他キーは即時素通し）",
                            );
                        }
                        Err(err) => {
                            let delay_ms = self.hook_backoff.failed(now_ms);
                            self.push_log(
                                true,
                                format!("{err}（{} 秒後にもう一度試します）", delay_ms / 1000),
                            );
                        }
                    }
                }
            } else if !should_hook && self.volume_hook.is_some() {
                self.stop_volume_hook();
                self.push_log(
                    false,
                    "音量アップの自動抑止フックを解除しました（UnhookWindowsHookEx）",
                );
            }
        }

        self.log_volume_suppression_stats(&gate);
    }

    /// 抑止統計の差分をログへ記録する（抑止発生・HID/LL の到着順序の観測）.
    fn log_volume_suppression_stats(&mut self, gate: &VolumeSuppressionGate) {
        let stats = gate.stats();
        let previous = self.last_volume_stats;
        self.last_volume_stats = stats;

        if stats.suppressed > previous.suppressed {
            self.push_log(
                false,
                format!(
                    "DJI 音量＋を抑止しました（VK_VOLUME_UP {} 回。累計 {} 回）",
                    stats.suppressed - previous.suppressed,
                    stats.suppressed
                ),
            );
        }
        if stats.ll_before_hid > previous.ll_before_hid {
            self.push_log(
                false,
                format!(
                    "DJI 押下より先に音量＋が届いたため、今回は抑止しませんでした（差 {} ms、累計 {} 回）",
                    stats.last_ll_before_hid_gap_ms, stats.ll_before_hid
                ),
            );
        }
    }

    /// 稼働中のフックがあるか.
    fn volume_hook_active(&self) -> bool {
        #[cfg(windows)]
        {
            self.volume_hook.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// 稼働中のフックがあれば解除して完全解放する.
    fn stop_volume_hook(&mut self) {
        #[cfg(windows)]
        if let Some(mut hook) = self.volume_hook.take() {
            hook.stop();
        }
    }

    fn tx_id_for_slot(&self, slot: TxSlot) -> Option<TxId> {
        let rx_id = self.connected_rx.first()?;
        // 受信機単位の許可（永続）は TX1 カードに対応する。エンジンの帰属と同じく、
        // TX 個体の観測がないときだけ使う。
        if slot == TxSlot::Tx1
            && self.engine.observations().is_empty()
            && self.engine.config().receiver_consent(rx_id).is_some()
        {
            if let Some(scope) = TxId::receiver_scope(rx_id) {
                return Some(scope);
            }
        }
        // ゼロドライバー HID 単体運用: RX 単位の手動登録は TX1 カードにだけ対応する。
        if slot == TxSlot::Tx1 && self.connected_rx.len() == 1 {
            if let Some(tx_id) = self.engine.rx_manual_binding(rx_id) {
                return Some(tx_id);
            }
        }
        let index = self
            .engine
            .observations()
            .iter()
            .position(|obs| obs.slot == slot && &obs.rx_instance_id == rx_id)?;
        match self.engine.attributions().get(index) {
            Some(smb_core::identity::TxAttribution::Verified { tx_id, .. }) => Some(tx_id.clone()),
            _ => None,
        }
    }

    fn manual_label_for_slot(&self, slot: TxSlot) -> String {
        // 既に確認済みならユーザー設定名、なければスロット既定名。
        if let Some(tx_id) = self.tx_id_for_slot(slot) {
            if let Some(name) = self
                .engine
                .config()
                .tx_profile(&tx_id)
                .and_then(|profile| profile.display_name.as_deref())
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                return name.to_string();
            }
        }
        default_tx_name(slot).to_string()
    }

    /// コマンドを処理する。
    pub fn handle_command(&mut self, command: RuntimeCommand) {
        self.handle_command_inner(command);
        // 設定・操作の ON/OFF・モード変更を抑止ゲートとフックへ即座に反映する。
        self.refresh_volume_suppression();
    }

    fn handle_command_inner(&mut self, command: RuntimeCommand) {
        match command {
            RuntimeCommand::Wake => {}
            RuntimeCommand::SetDryRun(dry_run) => {
                self.dry_run = dry_run;
                self.engine.target_mut().set_execution_mode(if dry_run {
                    ExecutionMode::DryRun
                } else {
                    ExecutionMode::Live
                });
                self.push_log(
                    false,
                    if dry_run {
                        "Dry-Run を有効にしました（状態読み取りと意図ログのみ。実際の操作は行いません）"
                    } else {
                        "Dry-Run を無効にしました（Live: 確認できた操作のみ実行）"
                    },
                );
            }
            RuntimeCommand::ToggleDryRun => {
                self.handle_command(RuntimeCommand::SetDryRun(!self.dry_run));
            }
            RuntimeCommand::SetTxMode { slot, mode } => match self.tx_id_for_slot(slot) {
                Some(tx_id) => {
                    let events = self.engine.set_tx_mode(&tx_id, mode);
                    self.process_events(events);
                    self.persist_config();
                }
                None => self.push_log(
                    true,
                    format!(
                        "{} は個体が確認されていないため操作モードを変更できません（通常/Skydive の切替は確認後に行えます）",
                        crate::model::tx_slot_label(slot)
                    ),
                ),
            },
            RuntimeCommand::ToggleTxMode { slot } => match self.tx_id_for_slot(slot) {
                Some(tx_id) => {
                    let current = self.engine.config().effective_mode(&tx_id);
                    let next = match current {
                        TxMode::Normal => TxMode::Skydive,
                        TxMode::Skydive => TxMode::Normal,
                    };
                    self.handle_command(RuntimeCommand::SetTxMode { slot, mode: next });
                }
                None => self.push_log(
                    true,
                    format!(
                        "{} は個体が確認されていないため操作モードを変更できません",
                        crate::model::tx_slot_label(slot)
                    ),
                ),
            },
            RuntimeCommand::SetTxDisplayName { slot, name } => match self.tx_id_for_slot(slot) {
                Some(tx_id) => {
                    let changed = self.engine.set_tx_display_name(&tx_id, name.as_deref());
                    if changed {
                        self.push_log(
                            false,
                            format!(
                                "{} の表示名を保存しました（ユーザー任意の名前。個体認識には使用しません）",
                                crate::model::tx_slot_label(slot)
                            ),
                        );
                        self.persist_config();
                    }
                }
                None => self.push_log(
                    true,
                    format!(
                        "{} は個体が確認されていないため表示名を変更できません（手動登録後に設定できます）",
                        crate::model::tx_slot_label(slot)
                    ),
                ),
            },
            RuntimeCommand::ReconfirmAndRegister { slot } => {
                let Some(rx_id) = self.connected_rx.first().cloned() else {
                    self.push_log(
                        true,
                        "RX が接続されていないため手動登録できません",
                    );
                    return;
                };
                let observation = self
                    .engine
                    .observations()
                    .iter()
                    .find(|obs| obs.slot == slot && obs.rx_instance_id == rx_id)
                    .cloned();
                let Some(observation) = observation else {
                    // ゼロドライバー HID 単体運用: TX 観測がない場合でも、TX1 かつ RX が
                    // 1 台だけのときに限り RX 単位の手動登録を許可する（判定はエンジン側）。
                    if slot == TxSlot::Tx1 {
                        let label = self.manual_label_for_slot(slot);
                        let _ = self.engine.request_receiver_version(&rx_id, 0);
                        match self.engine.register_rx_manual_binding(&rx_id, &label) {
                            Ok(tx_id) => self.push_log(
                                false,
                                format!(
                                    "{} を HID 単体の RX 手動登録として登録しました: {label}（{tx_id:?}。RX 再接続・2 台接続・スリープ復帰で自動解除されます）",
                                    crate::model::tx_slot_label(slot)
                                ),
                            ),
                            Err(err) => self.push_log(
                                true,
                                format!(
                                    "{} の RX 手動登録を拒否しました: {err}",
                                    crate::model::tx_slot_label(slot)
                                ),
                            ),
                        }
                        return;
                    }
                    self.push_log(
                        true,
                        format!(
                            "{} の観測がないため手動登録できません",
                            crate::model::tx_slot_label(slot)
                        ),
                    );
                    return;
                };
                let label = self.manual_label_for_slot(slot);
                // 再確認のため読み取り専用のバージョン要求を送る（allowlist 経由のみ）。
                let _ = self.engine.request_receiver_version(&rx_id, 0);
                match self.engine.register_manual_binding(&observation, &label) {
                    Ok(tx_id) => self.push_log(
                        false,
                        format!(
                            "{} を再確認し手動登録しました: {label}（{tx_id:?}）",
                            crate::model::tx_slot_label(slot)
                        ),
                    ),
                    Err(err) => self.push_log(
                        true,
                        format!(
                            "{} の手動登録を拒否しました: {err}",
                            crate::model::tx_slot_label(slot)
                        ),
                    ),
                }
            }
            RuntimeCommand::ClearBinding { slot } => {
                let Some(rx_id) = self.connected_rx.first().cloned() else {
                    self.push_log(true, "RX が接続されていないため解除できません");
                    return;
                };
                // 受信機単位の許可が TX1 カードに出ているときは、その許可を取り消す。
                if matches!(self.tx_id_for_slot(slot), Some(TxId::ReceiverScope(_))) {
                    self.handle_command(RuntimeCommand::RevokeReceiverConsent);
                    return;
                }
                let (mut removed, mut events) = self.engine.revoke_manual_binding(&rx_id, slot);
                if !removed && slot == TxSlot::Tx1 {
                    let (rx_removed, rx_events) = self.engine.revoke_rx_manual_binding(&rx_id);
                    removed = rx_removed;
                    events.extend(rx_events);
                }
                // ユーザー自身の解除は自動解除の通知対象にしない。
                let before = self.binding_revocations;
                self.process_events(events);
                self.binding_revocations = before;
                if removed {
                    self.push_log(
                        false,
                        format!(
                            "{} の手動登録を解除しました",
                            crate::model::tx_slot_label(slot)
                        ),
                    );
                } else {
                    self.push_log(
                        true,
                        format!(
                            "{} に解除できる手動登録はありません",
                            crate::model::tx_slot_label(slot)
                        ),
                    );
                }
            }
            RuntimeCommand::SetLaunchShortcut { shortcut } => {
                let trimmed = shortcut.trim().to_string();
                if trimmed.is_empty() {
                    self.engine.set_launch_shortcut_text(None);
                    self.engine.target_mut().set_launch_shortcut(None);
                    self.persist_config();
                    self.push_log(
                        false,
                        "Skydive 起動ショートカットを未設定にしました（自動ではキーを押しません）",
                    );
                } else {
                    match ShortcutSpec::parse(&trimmed) {
                        Ok(spec) => {
                            let canonical = spec.canonical_string();
                            self.engine.set_launch_shortcut_text(Some(canonical.clone()));
                            self.engine.target_mut().set_launch_shortcut(Some(spec));
                            self.persist_config();
                            self.push_log(
                                false,
                                format!("Skydive 起動ショートカットを {canonical} に設定しました"),
                            );
                        }
                        Err(err) => self.push_log(
                            true,
                            format!("起動ショートカットを解釈できません（保存しませんでした）: {err}"),
                        ),
                    }
                }
            }
            RuntimeCommand::SetDoubleTapWindowMs { ms } => {
                let events = self.engine.set_double_tap_window_ms(ms);
                self.process_events(events);
                let effective = self.engine.config().effective_double_tap_window_ms();
                self.persist_config();
                self.push_log(
                    false,
                    format!("二連続押下の判定窓を {effective} ms に設定しました（150〜800 ms に正規化）"),
                );
            }
            RuntimeCommand::SetDoublePressVerified(verified) => {
                let mut config = self.engine.config().clone();
                config.double_press_verified = verified;
                self.apply_config(config);
                self.persist_config();
                self.push_log(
                    false,
                    if verified {
                        "二連続押下を実機確認済みとして有効にしました（短押しと二連続押下が発火対象）"
                    } else {
                        "二連続押下を未確認に戻しました（短押しのみ発火。保留中の二連続は取り消します）"
                    },
                );
            }
            RuntimeCommand::ToggleDoublePressVerified => {
                let next = !self.engine.config().double_press_verified;
                self.handle_command(RuntimeCommand::SetDoublePressVerified(next));
            }
            RuntimeCommand::SetSmartSinglePress(enabled) => {
                self.engine.set_smart_single_press(enabled);
                self.persist_config();
                self.push_log(
                    false,
                    if enabled {
                        "「1回押しで起動と開始」を ON にしました（タスク実行中の下側単押しは Stop Skydive、その他の状態は従来のトグル、Unknown は無操作）"
                    } else {
                        "「1回押しで起動と開始」を OFF にしました（タスク実行中の下側単押しは従来どおり無操作）"
                    },
                );
            }
            RuntimeCommand::ToggleSmartSinglePress => {
                let next = !self.engine.config().smart_single_press;
                self.handle_command(RuntimeCommand::SetSmartSinglePress(next));
            }
            RuntimeCommand::StopSkydiveTask => {
                let result = self.engine.target_mut().stop_task();
                self.push_log(
                    !matches!(result, TargetResult::Confirmed),
                    format!("Skydive タスク停止の実行結果: {result:?}"),
                );
                self.collect_intents();
                self.refresh_skydive_now();
            }
            RuntimeCommand::SetAutostart(enabled) => match self.autostart.set_enabled(enabled) {
                Ok(()) => {
                    self.autostart_enabled = enabled;
                    self.push_log(
                        false,
                        if enabled {
                            "自動起動を ON にしました（HKCU\\...\\Run に登録。ユーザー操作による明示設定）"
                        } else {
                            "自動起動を OFF にしました（HKCU\\...\\Run から削除）"
                        },
                    );
                }
                Err(err) => self.push_log(true, format!("自動起動の設定に失敗しました: {err}")),
            },
            RuntimeCommand::ToggleAutostart => {
                let current = match self.autostart.is_enabled() {
                    Ok(value) => value,
                    Err(err) => {
                        self.push_log(true, format!("自動起動の状態を取得できません: {err}"));
                        return;
                    }
                };
                self.autostart_enabled = current;
                self.handle_command(RuntimeCommand::SetAutostart(!current));
            }
            RuntimeCommand::ExportDiagnostics { destination } => {
                match export_diagnostics(destination.as_deref()) {
                    Ok(path) => self.push_log(
                        false,
                        format!("匿名診断レポートを保存しました（音声なし）: {}", path.display()),
                    ),
                    Err(err) => self.push_log(true, err),
                }
            }
            RuntimeCommand::PowerSuspend => {
                self.push_log(
                    false,
                    "スリープ移行を検知しました。待機中のジェスチャーをキャンセルします",
                );
                let events = self.engine.on_system_suspend();
                self.process_events(events);
            }
            RuntimeCommand::PowerResume => {
                self.launch_display_hold = None;
                self.push_log(
                    false,
                    "スリープ復帰を検知しました。Listen-Guard に安全通知します（アプリ所有の聞き取りのみ停止試行）",
                );
                self.reset_topology();
                self.refresh_detection(false, "スリープ復帰後プローブ");
                self.refresh_skydive_now();
            }
            RuntimeCommand::DeviceChanged => {
                self.engine.adapter_mut().refresh_devices();
                self.refresh_detection(true, "デバイス変化後プローブ");
                self.refresh_skydive_now();
            }
            RuntimeCommand::ReloadConfig => {
                let result = storage::load_config(&self.config_path);
                if let Some(notice) = result.status.notice(&self.config_path) {
                    self.push_log(result.status.is_warning(), notice);
                } else {
                    self.push_log(false, "設定ファイルを再読み込みしました");
                }
                self.apply_config(result.config);
            }
            RuntimeCommand::SetDiagnosticMode(mode) => {
                self.diagnostic_mode = mode;
            }
            RuntimeCommand::DismissGuardWarning => {
                if let Some(warning) = &mut self.guard_warning {
                    warning.active = false;
                }
                self.guard_warning = None;
                self.engine.acknowledge_stop_unconfirmed();
            }
            RuntimeCommand::BeginPressToConsent => {
                let events = self
                    .engine
                    .begin_press_to_consent(self.now_ms(), unix_time_ms());
                self.process_events(events);
            }
            RuntimeCommand::CancelPressToConsent => {
                let events = self.engine.cancel_press_to_consent();
                self.process_events(events);
            }
            RuntimeCommand::SetReceiverButtonControl(enabled) => {
                let Some(rx_id) = self.engine.sole_receiver().map(str::to_string) else {
                    self.push_log(
                        true,
                        "受信機が 1 台だけつながっているときに切り替えられます",
                    );
                    return;
                };
                if self.engine.config().receiver_consent(&rx_id).is_none() {
                    self.push_log(
                        true,
                        "この受信機はまだ許可されていません。先に「下ボタンを押して許可」を行ってください",
                    );
                    return;
                }
                let events = self.engine.set_receiver_button_control(&rx_id, enabled);
                self.process_events(events);
            }
            RuntimeCommand::RevokeReceiverConsent => {
                let Some(rx_id) = self.connected_rx.first().cloned() else {
                    self.push_log(true, "受信機が接続されていないため取り消せません");
                    return;
                };
                let events = self.engine.revoke_receiver_consent(&rx_id);
                if events.is_empty() {
                    self.push_log(true, "この受信機に取り消せる許可はありません");
                }
                self.process_events(events);
            }
            RuntimeCommand::SetMaxListeningMinutes(minutes) => {
                self.engine.set_max_listening_minutes(minutes);
                let text = match self.engine.config().max_listening_minutes {
                    Some(minutes) => format!(
                        "聞き取りの上限時間を {minutes} 分にしました（このアプリが始めた聞き取りだけを自動で止めます）"
                    ),
                    None => "聞き取りの上限時間を無効にしました".to_string(),
                };
                self.push_log(false, text);
                self.persist_config();
            }
            RuntimeCommand::RefreshSkydive => {
                self.launch_display_hold = None;
                self.refresh_skydive_now();
            }
            RuntimeCommand::EnableSkydiveHelper => {
                // UAC 確認と接続待ちはこの（ワーカー）スレッドで行う。UI スレッドは
                // 固めず、実行前に「確認中」を公開する（begin_command）。
                self.helper_phase = HelperPhase::Starting;
                let outcome = self.engine.target_mut().enable_helper();
                self.helper_phase = HelperPhase::Idle;
                let (warning, message) = match &outcome {
                    HelperEnableOutcome::Connected { pid } => {
                        self.helper_notice = None;
                        (
                            false,
                            format!(
                                "Skydive 操作ヘルパーに接続しました（PID {pid}）。Skydive の操作（マイク開始/停止・タスク停止）はこのヘルパー経由で行います。"
                            ),
                        )
                    }
                    HelperEnableOutcome::Cancelled => {
                        let text = "管理者の確認がキャンセルされました。Skydive の操作は無効のままで、下ボタンを押しても Skydive は操作しません。".to_string();
                        self.helper_notice = Some(text.clone());
                        (true, text)
                    }
                    HelperEnableOutcome::NotFound => {
                        let text = "このアプリ自身の実行ファイルが見つからないため、Skydive 操作ヘルパーを起動できませんでした。アプリを再起動してから、もう一度お試しください。".to_string();
                        self.helper_notice = Some(text.clone());
                        (true, text)
                    }
                    HelperEnableOutcome::Rejected(detail) => {
                        let text =
                            format!("Skydive 操作ヘルパーの接続確認に失敗しました（{detail}）。");
                        self.helper_notice = Some(text.clone());
                        (true, text)
                    }
                    HelperEnableOutcome::Failed(detail) => {
                        let text = format!("Skydive 操作ヘルパーを起動できませんでした（{detail}）。");
                        self.helper_notice = Some(text.clone());
                        (true, text)
                    }
                };
                self.push_log(warning, message);
                // 接続できたら即座に再観測する（UIPI ブロックが解けた状態へ表示を更新）。
                self.refresh_skydive_now();
            }
            RuntimeCommand::DisableSkydiveHelper => {
                self.launch_display_hold = None;
                self.engine.target_mut().disable_helper();
                self.helper_notice = None;
                self.push_log(
                    false,
                    "Skydive 操作ヘルパーを切断しました（Shutdown 送信。Skydive の操作は無効に戻ります）。",
                );
                self.refresh_skydive_now();
            }
            RuntimeCommand::Shutdown => {
                // 終了時はフックを再設置せず、必ず UnhookWindowsHookEx で解放する。
                #[cfg(windows)]
                {
                    self.shutting_down = true;
                }
                let had_hook = self.volume_hook_active();
                self.stop_volume_hook();
                if had_hook {
                    self.push_log(
                        false,
                        "音量アップの自動抑止フックを解除しました（UnhookWindowsHookEx: アプリ終了）",
                    );
                }
                self.push_log(
                    false,
                    "アプリ終了の安全通知を実行します（アプリ所有の聞き取りのみ停止試行）",
                );
                let events = self.engine.on_app_exit();
                self.process_events(events);
                self.collect_intents();
                self.refresh_skydive_now();
                // 終了時にヘルパーを残さない（Shutdown 送信＋切断。孤児ゼロ）。
                self.engine.target_mut().disable_helper();
                self.helper_notice = None;
                self.persist_config();
            }
        }
    }

    fn process_events(&mut self, events: Vec<EngineEvent>) {
        for event in events {
            self.process_event(event);
        }
    }

    fn process_event(&mut self, event: EngineEvent) {
        let warning = event.is_warning();
        let mut skipped_observation = None;
        match &event {
            EngineEvent::Action {
                tx_id,
                outcome,
                feedback,
                ..
            } => {
                self.press_seq += 1;
                self.press_tx = Some(tx_id.clone());
                if !matches!(outcome, ActionOutcome::Skipped(_)) {
                    self.transition = None;
                } else if let Some(
                    reason @ (NoActionReason::TargetStateUnknown
                    | NoActionReason::TaskRunningSmartPressOff
                    | NoActionReason::NoTaskRunning),
                ) = feedback.reason
                {
                    // 判定は済んでいるが、操作しなかったので意図ログからは反映されない。
                    self.transition = None;
                    skipped_observation = Some(reason);
                }
            }
            EngineEvent::GateDenied { .. }
            | EngineEvent::ButtonIgnored { .. }
            | EngineEvent::ReceiverConsentGranted { .. } => {
                self.press_seq += 1;
                self.press_tx = None;
            }
            _ => {}
        }
        // どの押下にも必ずフィードバックがある（何もしなかった場合はその理由）。
        if let Some(feedback) = event.feedback() {
            self.last_feedback = Some(self.refine_feedback(feedback.clone()));
        }
        let persist = event.changes_persistent_config();
        let text = match &event {
            EngineEvent::Action {
                action,
                tx_id,
                outcome,
                ..
            } => format!("ボタン操作 {action:?} ({tx_id:?}) → {outcome:?}"),
            EngineEvent::GateDenied { denial, action, .. } => {
                format!("入力は実行されませんでした: {action:?} / {denial:?}")
            }
            EngineEvent::ButtonIgnored { button, action, .. } => {
                format!("AI 操作の対象外のボタン入力を無視しました: {button:?} {action:?}")
            }
            EngineEvent::GestureCancelled { reason, .. } => {
                format!("ジェスチャーをキャンセルしました: {reason:?}")
            }
            EngineEvent::Guard(guard) => self.apply_guard_event(guard),
            EngineEvent::MasterSwitchChanged { enabled } => {
                format!(
                    "マスター: {}",
                    if *enabled {
                        "有効"
                    } else {
                        "無効（一時停止中）"
                    }
                )
            }
            EngineEvent::ModeChanged { tx_id, mode } => {
                format!("操作モードを変更しました: {tx_id:?} → {mode:?}")
            }
            EngineEvent::ReceiverConnected { rx_instance_id } => {
                if !self.connected_rx.contains(rx_instance_id) {
                    self.connected_rx.push(rx_instance_id.clone());
                }
                let kind = crate::model::RxKind::from_instance_id(rx_instance_id);
                format!("RX が接続されました: {} ({rx_instance_id})", kind.label())
            }
            EngineEvent::ReceiverDisconnected { rx_instance_id } => {
                self.connected_rx.retain(|id| id != rx_instance_id);
                format!("RX が切断されました: {rx_instance_id}")
            }
            EngineEvent::ReceiverInfo(info) => format!("RX 情報を受信しました: {:?}", info.model),
            EngineEvent::AudioRouting { status, .. } => {
                format!("音声経路テレメトリを受信しました: {status:?}")
            }
            EngineEvent::ProtocolUnknown { detail, .. } => {
                format!("未記載の入力を受信しました（操作には使いません）: {detail}")
            }
            EngineEvent::UnrelatedUsbIgnored { .. } => {
                "対象外の USB デバイスを無視しました".to_string()
            }
            EngineEvent::ManualBindingsRevoked { count } => {
                self.binding_revocations += 1;
                format!("手動登録を {count} 件解除しました")
            }
            EngineEvent::AdapterError { message } => format!("アダプタエラー: {message}"),
            EngineEvent::TxTelemetry { telemetry, .. } => format!(
                "マイクの状態情報（電池など）を受信しました: {} 台分",
                telemetry.len()
            ),
            EngineEvent::PressToConsentStarted { .. } => {
                "許可の手順を始めました。マイクの下ボタンを 1 回押してください（この 1 回では Skydive を操作しません）".to_string()
            }
            EngineEvent::PressToConsentRefused { refusal } => refusal.message_ja().to_string(),
            EngineEvent::PressToConsentCancelled { reason } => reason.message_ja().to_string(),
            EngineEvent::ReceiverConsentGranted { feedback, .. } => feedback.message_ja.clone(),
            EngineEvent::ReceiverButtonControlChanged { enabled, .. } => format!(
                "「下ボタンで Skydive を操作」を{}にしました",
                if *enabled { "オン" } else { "オフ" }
            ),
            EngineEvent::ReceiverConsentRevoked { .. } => {
                "この受信機の下ボタン操作の許可を取り消しました".to_string()
            }
            EngineEvent::ListeningStartConfirmedLate { .. } => {
                "Skydive の聞き取り開始を確認しました（押下の直後には確認できませんでしたが、その後に始まりました。このアプリが始めた聞き取りとして扱います）".to_string()
            }
            other => format!("イベント: {other:?}"),
        };
        let warning = warning || matches!(event, EngineEvent::PressToConsentRefused { .. });
        self.push_log(warning, text);
        if persist {
            // 許可とその ON/OFF は、アプリ再起動・スリープ・再接続の後も残るよう保存する。
            self.persist_config();
        }
        if let Some(reason) = skipped_observation {
            self.launch_display_hold = None;
            let now = self.now_ms().max(self.display_clock_ms);
            let report = self
                .engine
                .target()
                .last_observation()
                .unwrap_or_else(|| self.engine.target().observe_report());
            self.apply_skydive_report_at(report, now);
            if reason == NoActionReason::TargetStateUnknown {
                self.held_display = None;
            }
        }
    }

    /// Skydive 側が操作を断った押下について、分かっている具体的な理由（Dry-Run・
    /// 起動ショートカット未設定など）に言い換える。それ以外はそのまま返す。
    fn refine_feedback(&self, feedback: PressFeedback) -> PressFeedback {
        let Some(reason) = feedback.reason else {
            return feedback;
        };
        // この押下で記録された意図ログがあれば、その「操作前の状態」を使う。
        let state_before = self
            .engine
            .target()
            .intent_log_records()
            .get(self.intents_seen..)
            .and_then(|records| records.last())
            .map(|record| record.state_before)
            .unwrap_or(self.skydive_report.state);
        let refined = reason.refine_target_refusal(
            self.dry_run,
            state_before,
            crate::model::launch_shortcut_configured(self.engine.config()),
            self.skydive_permission_required(),
        );
        if refined == reason {
            feedback
        } else {
            PressFeedback::nothing_done(refined)
        }
    }

    fn apply_guard_event(&mut self, guard: &GuardEvent) -> String {
        match guard {
            GuardEvent::StopConfirmed {
                trigger, target, ..
            } => {
                self.guard_warning = None;
                format!(
                    "Listen-Guard: {} — {target} の聞き取りを停止しました（確認済み）",
                    crate::model::guard_trigger_label(*trigger)
                )
            }
            GuardEvent::StopUnconfirmed {
                trigger,
                target,
                detail,
            } => {
                self.raise_guard_warning(*trigger, target, detail);
                format!(
                    "Listen-Guard 警告: {} — {target} の聞き取り停止を確認できませんでした（{detail}）",
                    crate::model::guard_trigger_label(*trigger)
                )
            }
            GuardEvent::NoOp { trigger, reason } => {
                if reason.to_ascii_lowercase().contains("unknown") {
                    self.raise_guard_warning(*trigger, "", reason);
                }
                format!(
                    "Listen-Guard: {} — 操作なし（{reason}）",
                    crate::model::guard_trigger_label(*trigger)
                )
            }
        }
    }

    fn raise_guard_warning(&mut self, trigger: GuardTrigger, target: &str, detail: &str) {
        self.guard_warning = Some(GuardWarningView {
            trigger,
            target: target.to_string(),
            detail: detail.to_string(),
            at_ms: self.now_ms(),
            active: true,
        });
    }

    fn collect_intents(&mut self) {
        self.collect_intents_at(self.now_ms());
    }

    /// 操作の記録を取り込み、あれば直後の画面を読む（`now_ms` は起動からの経過 ms）。
    fn collect_intents_at(&mut self, now_ms: u64) {
        let records: Vec<IntentRecord> = self
            .engine
            .target()
            .intent_log_records()
            .iter()
            .skip(self.intents_seen)
            .cloned()
            .collect();
        if records.is_empty() {
            return;
        }
        let confirmed_launch = self.engine.target_mut().take_confirmed_launch_listening();
        self.intents_seen += records.len();
        for record in &records {
            let view = ActionResultView {
                action: record.action,
                state_before: record.state_before,
                dry_run: record.dry_run,
                shortcut: record.shortcut.clone(),
                result: record.result.clone(),
                timestamp_ms: self.now_ms(),
            };
            let warning = matches!(view.result, TargetResult::Unconfirmed(_));
            let summary = view.summary();
            self.last_result = Some(view);
            self.push_log(warning, summary);
        }
        let arm_launch_hold = records.last().and_then(|last| {
            if last.action == "start_listening"
                && !last.dry_run
                && last.shortcut.is_some()
                && matches!(last.result, TargetResult::Confirmed)
            {
                confirmed_launch
                    .filter(|report| report.state == smb_core::target::SkydiveState::Listening)
            } else {
                None
            }
        });
        let refresh_now = if let Some(report) = arm_launch_hold {
            let hold_start = now_ms.max(self.now_ms()).max(self.display_clock_ms);
            self.display_clock_ms = hold_start;
            self.held_display = None;
            self.launch_display_hold = Some(LaunchDisplayHold {
                report,
                until_ms: hold_start.saturating_add(TRANSITION_GRACE_MS),
                next_reread_ms: None,
            });
            hold_start
        } else {
            self.launch_display_hold = None;
            now_ms
        };
        self.refresh_skydive_at(refresh_now);
    }
}

// ---------------------------------------------------------------------------
// スレッド実行
// ---------------------------------------------------------------------------

/// 共有スナップショット。
pub type SharedSnapshot = Arc<Mutex<DashboardSnapshot>>;

/// スナップショット更新後に呼ばれる通知コールバック（UI の `PostMessageW` 等）。
pub type UpdateNotifier = Box<dyn Fn() + Send + 'static>;

/// ワーカーへのハンドル。
pub struct WorkerHandle {
    commands: SyncSender<RuntimeCommand>,
    snapshot: SharedSnapshot,
    join: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    /// コマンドを非同期に送る。キューが満杯なら送らずに `false` を返す。
    pub fn try_send(&self, command: RuntimeCommand) -> bool {
        self.commands.try_send(command).is_ok()
    }

    /// 現在のスナップショットのコピーを返す。
    pub fn snapshot(&self) -> DashboardSnapshot {
        match self.snapshot.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// 共有スナップショットへの参照（テスト用）。
    pub fn shared(&self) -> &SharedSnapshot {
        &self.snapshot
    }

    /// 終了コマンドを送ってワーカーの終了を待つ。
    pub fn shutdown(mut self) {
        let _ = self.commands.send(RuntimeCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = self.commands.try_send(RuntimeCommand::Shutdown);
            let _ = join.join();
        }
    }
}

/// 残り時間（ms）を、画面に出る秒（切り上げ）の境目へそろえる。
///
/// 画面は秒単位で表示するので、同じ秒の間は「変化なし」として扱える。
fn shown_seconds_ms(remaining_ms: Option<u64>) -> Option<u64> {
    remaining_ms.map(|ms| ms.div_ceil(1000).saturating_mul(1000))
}

/// 前回公開したスナップショットと表示が同じかどうかの判定値（[`RuntimeWorker::publish_key`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct PublishKey {
    facts: SnapshotFacts,
    log_revision: u64,
    rx_count: usize,
    binding_revocations: u64,
    press_seq: u64,
    press_tx: Option<TxId>,
}

/// 表示が変わったときだけスナップショットを組み立てて公開する。
///
/// 待機中は毎周期（200ms）同じ内容になるので、ログ全件の複製・スナップショットの
/// 組み立て・UI への通知（UI 側の JSON 生成）を行わない。
#[derive(Debug, Default)]
pub struct SnapshotPublisher {
    last: Option<PublishKey>,
}

impl SnapshotPublisher {
    /// 表示が前回と違うときだけ公開する。公開したら `true`。
    pub fn publish_if_changed<A: ReceiverAdapter, T: RuntimeTarget, P: DetectionProbe>(
        &mut self,
        worker: &RuntimeWorker<A, T, P>,
        shared: &SharedSnapshot,
        notifier: &Option<UpdateNotifier>,
    ) -> bool {
        let key = worker.publish_key();
        if self.last.as_ref() == Some(&key) {
            return false;
        }
        publish(shared, worker.snapshot(), notifier);
        self.last = Some(key);
        true
    }

    /// 次回は内容に関係なく公開する（途中経過を別に公開した後など）。
    pub fn force_next(&mut self) {
        self.last = None;
    }
}

fn publish(
    shared: &SharedSnapshot,
    snapshot: DashboardSnapshot,
    notifier: &Option<UpdateNotifier>,
) {
    match shared.lock() {
        Ok(mut guard) => *guard = snapshot,
        Err(poisoned) => *poisoned.into_inner() = snapshot,
    }
    if let Some(notify) = notifier {
        notify();
    }
}

/// 実機アダプターは Consumer Control の音量＋を記述子で確認してから RX を接続する。
/// ここでは DJI VID を再確認し、その他の VID には能力を与えない。
fn is_dji_short_press_rx_instance(rx_instance_id: &str) -> bool {
    parse_device_id(rx_instance_id).is_some_and(|device| device.is_dji())
}

/// ワーカーを専用スレッドで起動する。最初のスナップショットが共有状態に
/// 入るまで待ってからハンドルを返す。
///
/// 生成スレッドに縛られる実行対象（COM クライアント等）は
/// [`spawn_worker_with`] を使い、ワーカースレッド上で生成すること。
pub fn spawn_worker<A, T, P>(
    adapter: A,
    target: T,
    probe: P,
    autostart: Box<dyn AutoStartBackend + Send>,
    options: WorkerOptions,
    notifier: Option<UpdateNotifier>,
) -> WorkerHandle
where
    A: ReceiverAdapter + Send + 'static,
    T: RuntimeTarget + Send + 'static,
    P: DetectionProbe + Send + 'static,
{
    spawn_worker_with(adapter, move || target, probe, autostart, options, notifier)
}

/// ワーカーを専用スレッドで起動し、`RuntimeTarget` はそのスレッド内で
/// `build_target` を呼んで生成する。
///
/// COM クライアントのように生成スレッド・使用スレッドが同一である必要がある
/// 依存を、`unsafe impl Send` を使わずに渡すための入口。`build_target` と
/// 生成された `RuntimeTarget` はどちらもワーカースレッドの中だけで扱われ、
/// 別スレッドへ移動しない。
pub fn spawn_worker_with<A, T, P, F>(
    adapter: A,
    build_target: F,
    probe: P,
    autostart: Box<dyn AutoStartBackend + Send>,
    options: WorkerOptions,
    notifier: Option<UpdateNotifier>,
) -> WorkerHandle
where
    A: ReceiverAdapter + Send + 'static,
    T: RuntimeTarget + 'static,
    P: DetectionProbe + Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (command_tx, command_rx) = mpsc::sync_channel::<RuntimeCommand>(COMMAND_CHANNEL_CAPACITY);
    let mut adapter = adapter;
    let wake_tx = command_tx.clone();
    adapter.set_waker(Arc::new(move || {
        // 満杯なら次の周期で取り込まれるため、HID スレッドは待たせない。
        let _ = wake_tx.try_send(RuntimeCommand::Wake);
    }));
    let shared: SharedSnapshot = Arc::new(Mutex::new(placeholder_snapshot(&options)));
    let thread_shared = Arc::clone(&shared);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(0);

    let join = thread::Builder::new()
        .name("smb-app-worker".to_string())
        .spawn(move || {
            let target = build_target();
            let mut worker = RuntimeWorker::new(adapter, target, probe, autostart, options);
            let mut publisher = SnapshotPublisher::default();
            publisher.publish_if_changed(&worker, &thread_shared, &notifier);
            let _ = ready_tx.send(());

            loop {
                match command_rx.recv_timeout(Duration::from_millis(WORKER_TICK_INTERVAL_MS)) {
                    Ok(RuntimeCommand::Shutdown) => {
                        worker.handle_command(RuntimeCommand::Shutdown);
                        publish(&thread_shared, worker.snapshot(), &notifier);
                        break;
                    }
                    Ok(command) => {
                        // Skydive 操作ヘルパーの有効化は UAC 確認と接続待ちで
                        // ワーカーが止まるため、「確認中」を先に UI へ公開してから実行する。
                        if let Some(snapshot) = worker.begin_command(&command) {
                            publish(&thread_shared, snapshot, &notifier);
                            // 途中経過を出したので、結果は内容に関係なく公開する。
                            publisher.force_next();
                        }
                        worker.handle_command(command);
                        worker.tick();
                        publisher.publish_if_changed(&worker, &thread_shared, &notifier);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        // 待機中は表示が変わらないので、ここでは何も公開されない。
                        worker.tick();
                        publisher.publish_if_changed(&worker, &thread_shared, &notifier);
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        worker.handle_command(RuntimeCommand::Shutdown);
                        publish(&thread_shared, worker.snapshot(), &notifier);
                        break;
                    }
                }
            }
        })
        .expect("ワーカースレッドを起動できませんでした");

    // 初回スナップショット公開を待つ。
    let _ = ready_rx.recv();
    WorkerHandle {
        commands: command_tx,
        snapshot: shared,
        join: Some(join),
    }
}

fn placeholder_snapshot(options: &WorkerOptions) -> DashboardSnapshot {
    build_snapshot(SnapshotFacts {
        config: options.config.clone(),
        dry_run: options.dry_run,
        diagnostic_mode: options.diagnostic_mode,
        receiver: None,
        audio_routing: None,
        observations: Vec::new(),
        attributions: Vec::new(),
        rx_manual_binding: None,
        rx_manual_registration_available: false,
        skydive: StateReport::unreadable("ワーカー起動待ち"),
        skydive_helper: SkydiveHelperView::disconnected(),
        last_result: None,
        guard_warning: None,
        detection: DetectionStatusView::default(),
        autostart_enabled: options.autostart_enabled,
        config_path: options.config_path.display().to_string(),
        capabilities: smb_core::capabilities::CapabilityMatrix::default(),
        log: Vec::new(),
        now_ms: 0,
        control: ControlFacts::default(),
    })
}

/// 許可の記録に残す現在時刻（Unix エポックからのミリ秒）。時計が不正なら 0。
fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// `shutdown` 用に、未使用の `Receiver` 型を型エイリアスとして再輸出しないためのダミー参照。
#[allow(dead_code)]
fn _assert_receiver_type(_: Option<Receiver<RuntimeCommand>>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::model::SkydiveHelperState;

    use smb_core::capabilities::{Capability, SupportState};
    use smb_core::event::{ButtonKind, EventEvidence, RawButtonAction, RawButtonEvent};
    use smb_core::identity::TxObservation;
    use smb_core::target::SkydiveState;
    use smb_dji::adapter::{AdapterEvent, MockReceiverAdapter};

    use crate::autostart::InMemoryAutoStart;
    use crate::model::DetectionMethod;

    // ----- モック UIA / Shortcut -----

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum UiState {
        NotRunning,
        Idle,
        Listening,
        TaskRunning,
        /// 聞き取りの接続中: 入力欄のマイクボタンが「Starting voice…」。ウィンドウと
        /// キャプチャは [`UiState::ComposerListening`] と同じ（軽量信号では区別できない）で、
        /// 止めるボタンを確認できないので状態は判定できない。
        StartingVoice,
        /// 入力欄を開いたままの聞き取り中: ピルはなく、マイクボタンが「Stop Voice」。
        ComposerListening,
    }

    struct MockUiState {
        state: UiState,
        stop_effect: bool,
        stop_task_effect: bool,
        calls: Vec<&'static str>,
        helper: HelperStatus,
        enable_outcome: Option<HelperEnableOutcome>,
        uipi_blocked: bool,
        /// 聞き取り開始の操作をした直後の状態（既定は聞き取り中）。
        start_lands_in: UiState,
        /// 軽量信号を返すか（実機用バックエンドと同じ動き）。既定は返さない。
        light: bool,
        /// 画面（スナップショット）を読まれた回数。
        snapshots: usize,
        /// スクリプトされたスナップショット列（空でなければ先頭から返す）。
        scripted: std::collections::VecDeque<smb_skydive::UiSnapshot>,
        /// スクリプトが空のときに返すカスタムスナップショット（`None` なら `state` を使う）。
        custom: Option<smb_skydive::UiSnapshot>,
    }

    impl MockUiState {
        /// いまの画面の内容。
        fn current(&self) -> smb_skydive::UiSnapshot {
            use smb_skydive::uia::fixtures;
            if self.uipi_blocked {
                return fixtures::blocked_by_integrity(true, smb_skydive::CaptureState::Active);
            }
            if let Some(custom) = &self.custom {
                return custom.clone();
            }
            match self.state {
                UiState::NotRunning => smb_skydive::UiSnapshot::not_running(),
                UiState::Idle => fixtures::idle(),
                UiState::Listening => fixtures::listening(),
                UiState::TaskRunning => fixtures::task_running_without_title("Drafting the report"),
                UiState::StartingVoice => {
                    fixtures::composer_voice("Starting voice…", smb_skydive::CaptureState::Active)
                }
                UiState::ComposerListening => {
                    fixtures::composer_voice("Stop Voice", smb_skydive::CaptureState::Active)
                }
            }
        }
    }

    #[derive(Clone)]
    struct MockUi {
        inner: Arc<Mutex<MockUiState>>,
    }

    impl MockUi {
        fn idle() -> Self {
            Self {
                inner: Arc::new(Mutex::new(MockUiState {
                    state: UiState::Idle,
                    stop_effect: true,
                    stop_task_effect: true,
                    calls: Vec::new(),
                    helper: HelperStatus::Disconnected,
                    enable_outcome: None,
                    uipi_blocked: false,
                    start_lands_in: UiState::Listening,
                    light: false,
                    snapshots: 0,
                    scripted: std::collections::VecDeque::new(),
                    custom: None,
                })),
            }
        }

        fn push_scripted(&self, frames: Vec<smb_skydive::UiSnapshot>) {
            let mut inner = self.inner.lock().unwrap();
            for frame in frames {
                inner.scripted.push_back(frame);
            }
        }

        fn set_custom(&self, snapshot: Option<smb_skydive::UiSnapshot>) {
            self.inner.lock().unwrap().custom = snapshot;
        }

        /// テスト用: 実機用バックエンドと同じく軽量信号を返すようにする。
        fn enable_light_signal(&self) {
            self.inner.lock().unwrap().light = true;
        }

        /// テスト用: Skydive 側で状態が変わった（アプリの操作によらない変化）。
        fn set_state(&self, state: UiState) {
            self.inner.lock().unwrap().state = state;
        }

        /// 画面（スナップショット）を読まれた回数。
        fn snapshots(&self) -> usize {
            self.inner.lock().unwrap().snapshots
        }

        /// テスト用: UIPI 権限ブロック中（Skydive がマイク使用中）の観測にする。
        fn set_uipi_blocked(&self) {
            self.inner.lock().unwrap().uipi_blocked = true;
        }

        fn calls(&self) -> Vec<&'static str> {
            self.inner.lock().unwrap().calls.clone()
        }

        fn state(&self) -> UiState {
            self.inner.lock().unwrap().state
        }

        /// テスト用: 次回 `enable_helper()` が返す結果を決める（既定は Connected）。
        fn set_enable_outcome(&self, outcome: HelperEnableOutcome) {
            self.inner.lock().unwrap().enable_outcome = Some(outcome);
        }
    }

    impl HelperControl for MockUi {
        fn helper_status(&self) -> HelperStatus {
            self.inner.lock().unwrap().helper.clone()
        }

        fn enable_helper(&mut self) -> HelperEnableOutcome {
            let mut inner = self.inner.lock().unwrap();
            inner.calls.push("enable_helper");
            let outcome = inner
                .enable_outcome
                .clone()
                .unwrap_or(HelperEnableOutcome::Connected { pid: 4242 });
            if let HelperEnableOutcome::Connected { pid } = &outcome {
                inner.helper = HelperStatus::Connected { pid: *pid };
            }
            outcome
        }

        fn disable_helper(&mut self) {
            let mut inner = self.inner.lock().unwrap();
            inner.calls.push("disable_helper");
            inner.helper = HelperStatus::Disconnected;
        }
    }

    impl SkydiveUiBackend for MockUi {
        fn snapshot(&self) -> Result<smb_skydive::UiSnapshot, smb_skydive::UiError> {
            let mut inner = self.inner.lock().unwrap();
            inner.snapshots += 1;
            if let Some(next) = inner.scripted.pop_front() {
                inner.custom = Some(next.clone());
                return Ok(next);
            }
            Ok(inner.current())
        }

        fn light_signal(&self) -> Option<LightSignal> {
            let inner = self.inner.lock().unwrap();
            inner
                .light
                .then(|| LightSignal::from_snapshot(&inner.current()))
        }

        fn start_listening(&self) -> Result<(), smb_skydive::UiError> {
            let mut inner = self.inner.lock().unwrap();
            inner.calls.push("start");
            if inner.scripted.is_empty() {
                inner.custom = None;
                inner.state = inner.start_lands_in;
            }
            Ok(())
        }

        fn stop_listening(&self) -> Result<(), smb_skydive::UiError> {
            let mut inner = self.inner.lock().unwrap();
            inner.calls.push("stop");
            if inner.stop_effect {
                inner.state = UiState::Idle;
            }
            Ok(())
        }

        fn stop_task(&self) -> Result<(), smb_skydive::UiError> {
            let mut inner = self.inner.lock().unwrap();
            inner.calls.push("stop_task");
            if inner.stop_task_effect {
                inner.state = UiState::Idle;
            }
            Ok(())
        }

        fn stop_composer(&self) -> Result<(), smb_skydive::UiError> {
            let mut inner = self.inner.lock().unwrap();
            inner.calls.push("stop_composer");
            if inner.stop_effect && inner.stop_task_effect {
                inner.custom = None;
                inner.scripted.clear();
                inner.state = UiState::Idle;
            }
            Ok(())
        }
    }

    struct MockSender {
        sent: Arc<Mutex<Vec<String>>>,
        on_send: Option<Box<dyn FnMut() + Send>>,
    }

    impl MockSender {
        fn new() -> Self {
            Self {
                sent: Arc::new(Mutex::new(Vec::new())),
                on_send: None,
            }
        }

        fn with_on_send(on_send: impl FnMut() + Send + 'static) -> (Self, Arc<Mutex<Vec<String>>>) {
            let sent = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    sent: Arc::clone(&sent),
                    on_send: Some(Box::new(on_send)),
                },
                sent,
            )
        }
    }

    impl ShortcutSender for MockSender {
        fn send(&mut self, spec: &ShortcutSpec) -> Result<(), smb_skydive::ShortcutError> {
            self.sent.lock().unwrap().push(spec.canonical_string());
            if let Some(cb) = &mut self.on_send {
                cb();
            }
            Ok(())
        }
    }

    // ----- モックプローブ -----

    struct FixedProbe {
        report: ProbeReport,
    }

    impl FixedProbe {
        fn unbound_bulk() -> Self {
            Self {
                report: ProbeReport {
                    detection: DetectionStatusView {
                        hid: DetectionMethodStatus {
                            method: DetectionMethod::Hid,
                            state: DetectionState::NotPresent,
                            detail: "DJI HID コレクションなし".to_string(),
                        },
                        bulk: DetectionMethodStatus {
                            method: DetectionMethod::WinUsbPassiveBulk,
                            state: DetectionState::NotBound,
                            detail: "MI_04 は WinUSB 未バインド (Code 28)".to_string(),
                        },
                    },
                    target_present: true,
                },
            }
        }
    }

    impl DetectionProbe for FixedProbe {
        fn probe(&self) -> ProbeReport {
            self.report.clone()
        }
    }

    // ----- 一時ディレクトリ -----

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "smb-app-runtime-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("temp dir");
            Self { path }
        }

        fn config_path(&self) -> PathBuf {
            self.path.join("config.json")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    type TestWorker =
        RuntimeWorker<MockReceiverAdapter, SkydiveController<MockUi, MockSender>, FixedProbe>;

    fn worker_with(
        ui: MockUi,
        sender: MockSender,
        config: AppConfig,
        config_path: PathBuf,
    ) -> TestWorker {
        let target = SkydiveController::new(ui, sender, ExecutionMode::Live)
            .with_settle_policy(smb_skydive::SettlePolicy::immediate());
        let options = WorkerOptions {
            config,
            config_path,
            autostart_enabled: false,
            dry_run: false,
            diagnostic_mode: DiagnosticMode::Normal,
            startup_notice: None,
        };
        RuntimeWorker::new(
            MockReceiverAdapter::new(),
            target,
            FixedProbe::unbound_bulk(),
            Box::new(InMemoryAutoStart::default()),
            options,
        )
    }

    fn observation(
        rx: &str,
        rx_serial: Option<&str>,
        slot: TxSlot,
        tx_serial: Option<&str>,
    ) -> TxObservation {
        TxObservation {
            rx_instance_id: rx.to_string(),
            rx_serial: rx_serial.map(str::to_string),
            slot,
            tx_serial: tx_serial.map(str::to_string),
        }
    }

    fn lower_short(rx: &str, slot: TxSlot, timestamp_ms: u64) -> RawButtonEvent {
        RawButtonEvent {
            rx_instance_id: rx.to_string(),
            tx_slot: Some(slot),
            button: ButtonKind::LowerLink,
            action: RawButtonAction::ShortPress,
            timestamp_ms,
            evidence: EventEvidence::Mock,
        }
    }

    /// 受信機・TX 個体・Skydive モード・能力確認を設定して Listening 開始可能にする。
    fn listening_setup(worker: &mut TestWorker) {
        let tx_serial = "TXA00000000001";
        let tx_id = TxId::hardware_serial(tx_serial).expect("valid serial");
        worker
            .engine_mut()
            .adapter_mut()
            .connect_receiver("rx-1", Some("RX000000000001"));
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.engine_mut().adapter_mut().set_observations(
            "rx-1",
            Some("RX000000000001"),
            vec![observation(
                "rx-1",
                Some("RX000000000001"),
                TxSlot::Tx1,
                Some(tx_serial),
            )],
        );
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker
            .engine_mut()
            .set_capability(Capability::LowerShortPress, SupportState::Verified);
        let events = worker.engine_mut().set_master_enabled(true);
        worker.process_events(events);
        let events = worker.engine_mut().set_tx_mode(&tx_id, TxMode::Skydive);
        worker.process_events(events);
        worker.tick();
    }

    fn press_short(worker: &mut TestWorker, at_ms: u64) {
        worker
            .engine_mut()
            .adapter_mut()
            .push_button(lower_short("rx-1", TxSlot::Tx1, at_ms));
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.tick();
    }

    // ----- テスト -----

    #[test]
    fn startup_runs_read_only_probe_and_keeps_defaults_safe() {
        let dir = TempDir::new("startup");
        let ui = MockUi::idle();
        let worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        let snapshot = worker.snapshot();
        // 「一時停止」は無い。許可した受信機がないので、何も操作しない状態で始まる。
        assert!(snapshot.master_enabled);
        assert!(!snapshot.consent.has_consent);
        assert!(!snapshot.consent.button_control);
        assert!(!snapshot.dry_run);
        assert!(!snapshot.settings.autostart_enabled);
        assert_eq!(snapshot.settings.shortcut_text(), "Ctrl+Shift+Space");
        assert_eq!(snapshot.detection.bulk.state, DetectionState::NotBound);
        assert_eq!(snapshot.detection.hid.state, DetectionState::NotPresent);
        let log = snapshot
            .log
            .iter()
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("読み取り専用プローブ"));
        assert!(log.contains("ドライバーは変更しません"));
        assert!(log.contains("MI_04 は WinUSB 未バインド"));
        // 起動によって設定ファイルもレジストリも変更されない。
        assert!(!dir.config_path().exists());
        assert!(ui.calls().is_empty());
        let _ = worker;
    }

    #[test]
    fn an_old_config_with_the_master_switch_off_never_leaves_the_app_paused() {
        use smb_core::status::BridgeVisualState;

        // 以前の版が保存した「一時停止中」の設定。
        let dir = TempDir::new("no-pause");
        let paused = AppConfig {
            master_enabled: false,
            ..AppConfig::default()
        };
        assert!(!paused.master_enabled);
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            paused.clone(),
            dir.config_path(),
        );
        assert!(worker.snapshot().master_enabled);
        assert!(worker.engine().config().master_enabled);

        // 操作できる構成にすれば、そのまま下ボタンで聞き取りを始められる。
        listening_setup(&mut worker);
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);
        press_short(&mut worker, 1_000);
        assert_eq!(ui.calls(), vec!["start"]);
        assert_eq!(ui.state(), UiState::Listening);

        // 保存される設定も、再読み込みした古いファイルも、一時停止に戻さない。
        worker.handle_command(RuntimeCommand::SetSmartSinglePress(false));
        assert!(
            storage::load_config(&dir.config_path())
                .config
                .master_enabled
        );
        storage::save_config(&dir.config_path(), &paused).expect("write old config");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.snapshot().master_enabled);
        assert!(worker.engine().config().master_enabled);
        assert!(!worker
            .snapshot()
            .log
            .iter()
            .any(|entry| entry.message.contains("一時停止")));
    }

    #[test]
    fn toggle_dry_run_switches_controller_mode_and_blocks_actions() {
        let dir = TempDir::new("dryrun");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        // 通常は聞き取り開始できる（この時点ではまだ押していない）。
        worker.handle_command(RuntimeCommand::ToggleDryRun);
        assert!(worker.snapshot().dry_run);
        assert_eq!(
            worker.engine().target().execution_mode(),
            ExecutionMode::DryRun
        );

        // Dry-Run 中の操作は実 UIA を呼ばない。
        press_short(&mut worker, 1_000);
        assert!(ui.calls().is_empty());
        assert_eq!(ui.state(), UiState::Idle);
        let snapshot = worker.snapshot();
        let last = snapshot.skydive.last_result.expect("intent recorded");
        assert!(last.dry_run);
        assert!(matches!(last.result, TargetResult::Rejected(_)));
        let log = snapshot
            .log
            .iter()
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("Dry-Run"));

        // Dry-Run を解除すると実操作が走る。
        worker.handle_command(RuntimeCommand::SetDryRun(false));
        press_short(&mut worker, 2_000);
        assert_eq!(ui.calls(), vec!["start"]);
        assert_eq!(ui.state(), UiState::Listening);
    }

    #[test]
    fn tx_mode_toggle_requires_verified_identity() {
        let dir = TempDir::new("txmode");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        // RX 未接続では切替できない。
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert!(worker.snapshot().tx_cards[0].mode == TxMode::Normal);
        let log = worker
            .log_ring()
            .to_vec()
            .iter()
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("個体が確認されていない"));

        // シリアル確認済み TX を接続する。
        worker
            .engine_mut()
            .adapter_mut()
            .connect_receiver("rx-1", Some("RX000000000001"));
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.engine_mut().adapter_mut().set_observations(
            "rx-1",
            Some("RX000000000001"),
            vec![observation(
                "rx-1",
                Some("RX000000000001"),
                TxSlot::Tx1,
                Some("TXA00000000001"),
            )],
        );
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.tick();

        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.tx_cards[0].mode, TxMode::Skydive);
        assert!(snapshot.tx_cards[0].summary_line().contains("Skydive"));
        assert_eq!(snapshot.rx.recognized_tx_count, 1);
        // 設定ファイルへ保存されている。
        let loaded = storage::load_config(&dir.config_path());
        let tx_id = TxId::hardware_serial("TXA00000000001").unwrap();
        assert_eq!(loaded.config.tx_mode(&tx_id), TxMode::Skydive);
    }

    #[test]
    fn ambiguous_tx_manual_registration_and_clear_binding() {
        let dir = TempDir::new("manual");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        worker
            .engine_mut()
            .adapter_mut()
            .connect_receiver("rx-1", Some("RX000000000001"));
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.engine_mut().adapter_mut().set_observations(
            "rx-1",
            Some("RX000000000001"),
            vec![observation(
                "rx-1",
                Some("RX000000000001"),
                TxSlot::Tx1,
                None,
            )],
        );
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.tick();

        let snapshot = worker.snapshot();
        let card = &snapshot.tx_cards[0];
        assert!(matches!(
            card.identity,
            crate::model::IdentityBadge::Ambiguous { .. }
        ));
        assert!(card.can_reconfirm_register);
        assert!(card.can_clear_binding);
        assert!(!card.can_toggle_mode);
        // 曖昧なまま操作モードの切替を試みても変更されない。
        worker.handle_command(RuntimeCommand::SetTxMode {
            slot: TxSlot::Tx1,
            mode: TxMode::Skydive,
        });
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Normal);

        // 手動登録。
        worker.handle_command(RuntimeCommand::ReconfirmAndRegister { slot: TxSlot::Tx1 });
        let snapshot = worker.snapshot();
        let card = &snapshot.tx_cards[0];
        assert!(matches!(
            card.identity,
            crate::model::IdentityBadge::ManualVerified { .. }
        ));
        assert!(card.can_toggle_mode);
        assert!(!card.can_reconfirm_register);
        assert!(card.can_clear_binding);

        // 手動登録した個体に操作モードを設定できる。
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Skydive);

        // 解除すると曖昧に戻る。
        worker.handle_command(RuntimeCommand::ClearBinding { slot: TxSlot::Tx1 });
        let snapshot = worker.snapshot();
        assert!(matches!(
            snapshot.tx_cards[0].identity,
            crate::model::IdentityBadge::Ambiguous { .. }
        ));
        assert!(!snapshot.tx_cards[0].can_toggle_mode);
    }

    #[test]
    fn resume_resyncs_receivers_and_counts_only_automatic_revocations() {
        const RX: &str = "hid#vid_2ca3&pid_4015&mi_03&col01#a";
        let dir = TempDir::new("resync");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, RX);
        let register = RuntimeCommand::ReconfirmAndRegister { slot: TxSlot::Tx1 };

        // ユーザー自身の解除は通知対象にしない。
        worker.handle_command(register.clone());
        worker.handle_command(RuntimeCommand::ClearBinding { slot: TxSlot::Tx1 });
        assert_eq!(worker.snapshot().binding_revocations, 0);

        worker.handle_command(register);
        worker.handle_command(RuntimeCommand::PowerResume);
        assert_eq!(worker.engine().adapter().rescan_count(), 1);
        assert_eq!(worker.snapshot().binding_revocations, 1);

        // アダプタの再通知は復帰処理の中で取り込み、RX がすぐに戻る。
        let adapter = worker.engine_mut().adapter_mut();
        adapter.push_event(AdapterEvent::ReceiverDisconnected {
            rx_instance_id: RX.to_string(),
        });
        adapter.push_event(AdapterEvent::ReceiverConnected {
            rx_instance_id: RX.to_string(),
            rx_serial: None,
        });
        worker.handle_command(RuntimeCommand::PowerResume);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.rx_count, 1);
        assert!(snapshot.rx_manual_registration_available);
        assert!(!snapshot
            .log
            .iter()
            .any(|entry| entry.message.contains("RX 切断")));
    }

    #[test]
    fn autostart_is_off_until_explicitly_toggled() {
        let dir = TempDir::new("autostart");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        // 起動直後: OFF。
        assert!(!worker.snapshot().settings.autostart_enabled);
        worker.tick();
        assert!(!worker.snapshot().settings.autostart_enabled);

        // ユーザー操作で ON。
        worker.handle_command(RuntimeCommand::ToggleAutostart);
        assert!(worker.snapshot().settings.autostart_enabled);
        assert!(worker.snapshot().settings.autostart_text().contains("ON"));

        // ユーザー操作で OFF。
        worker.handle_command(RuntimeCommand::ToggleAutostart);
        assert!(!worker.snapshot().settings.autostart_enabled);
        assert!(worker.snapshot().settings.autostart_text().contains("OFF"));
    }

    #[test]
    fn app_exit_stops_app_owned_listening_and_confirms() {
        let dir = TempDir::new("exit-ok");
        let ui = MockUi::idle();
        let sender = MockSender::new();
        let mut worker = worker_with(ui.clone(), sender, AppConfig::default(), dir.config_path());
        listening_setup(&mut worker);
        press_short(&mut worker, 1_000);
        assert_eq!(ui.state(), UiState::Listening);
        assert_eq!(worker.snapshot().skydive.state, SkydiveState::Listening);

        worker.handle_command(RuntimeCommand::Shutdown);
        // アプリ所有の聞き取りだけを停止試行し、確認できた。
        // 終了時は必ず Skydive 操作ヘルパーを切断する（孤児ゼロ）。
        assert_eq!(ui.calls(), vec!["start", "stop", "disable_helper"]);
        assert_eq!(ui.state(), UiState::Idle);
        let snapshot = worker.snapshot();
        assert!(snapshot.guard_warning.is_none());
        assert_eq!(snapshot.skydive.state, SkydiveState::IdleNotListening);
        let log = snapshot
            .log
            .iter()
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("アプリ所有の聞き取りのみ停止試行"));
        assert!(log.contains("停止しました"));
    }

    #[test]
    fn app_exit_with_unconfirmed_stop_raises_guard_warning() {
        let dir = TempDir::new("exit-warn");
        let ui = MockUi::idle();
        let sender = MockSender::new();
        let mut worker = worker_with(ui.clone(), sender, AppConfig::default(), dir.config_path());
        listening_setup(&mut worker);
        press_short(&mut worker, 1_000);
        assert_eq!(ui.state(), UiState::Listening);
        // 停止操作が効かない（未確認になる）状態にする。
        ui.inner.lock().unwrap().stop_effect = false;

        worker.handle_command(RuntimeCommand::Shutdown);
        let snapshot = worker.snapshot();
        let warning = snapshot
            .guard_warning
            .expect("guard warning must be raised");
        assert!(warning.active);
        assert_eq!(warning.trigger, GuardTrigger::AppExit);
        assert!(warning.title().contains("Listen-Guard 警告"));
        assert!(warning.body().contains("Skydive の画面"));
        assert_eq!(snapshot.skydive.state, SkydiveState::Listening);
        let log = snapshot
            .log
            .iter()
            .map(|entry| entry.level)
            .collect::<Vec<_>>();
        assert!(log.contains(&crate::model::LogLevel::Warning));
    }

    #[test]
    fn externally_started_listening_is_not_stopped_on_exit() {
        let dir = TempDir::new("exit-external");
        let ui = MockUi::idle();
        let sender = MockSender::new();
        let mut worker = worker_with(ui.clone(), sender, AppConfig::default(), dir.config_path());
        // ユーザーが Skydive を直接 Listening にした（アプリは開始していない）。
        ui.inner.lock().unwrap().state = UiState::Listening;
        worker.tick();

        worker.handle_command(RuntimeCommand::Shutdown);
        // 外部開始の聞き取りは停止しない。ヘルパーの切断だけは必ず行う（孤児ゼロ）。
        assert_eq!(ui.calls(), vec!["disable_helper"]);
        assert_eq!(ui.state(), UiState::Listening);
        assert!(worker.snapshot().guard_warning.is_none());
    }

    #[test]
    fn power_resume_stops_app_owned_listening_and_clears_topology() {
        let dir = TempDir::new("resume");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        press_short(&mut worker, 1_000);
        assert_eq!(ui.state(), UiState::Listening);

        worker.handle_command(RuntimeCommand::PowerResume);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        assert_eq!(ui.state(), UiState::Idle);
        let snapshot = worker.snapshot();
        assert!(!snapshot.rx.connected);
        assert_eq!(snapshot.rx.recognized_tx_count, 0);
        let log = snapshot
            .log
            .iter()
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("スリープ復帰を検知"));
        assert!(log.contains("停止しました"));
    }

    #[test]
    fn switching_control_off_stops_app_owned_listening_with_warning_on_failure() {
        // 以前の「一時停止」と同じ安全動作を、1 つだけ残したスイッチが受け持つ。
        let dir = TempDir::new("control-off");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        press_short(&mut worker, 1_000);
        assert_eq!(ui.state(), UiState::Listening);
        ui.inner.lock().unwrap().stop_effect = false;

        worker.handle_command(RuntimeCommand::SetTxMode {
            slot: TxSlot::Tx1,
            mode: TxMode::Normal,
        });
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.tx_cards[0].mode, TxMode::Normal);
        let warning = snapshot.guard_warning.expect("warning");
        assert_eq!(warning.trigger, GuardTrigger::ModeChanged);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        assert_eq!(ui.state(), UiState::Listening);
        // OFF の間は、押しても何も操作しない。
        press_short(&mut worker, 5_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
    }

    #[test]
    fn device_change_with_same_presence_does_not_reset_topology() {
        let dir = TempDir::new("devchange");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        assert!(worker.snapshot().rx.connected);
        // FixedProbe は常に target_present = true なので変化なし → リセットしない。
        worker.handle_command(RuntimeCommand::DeviceChanged);
        assert!(worker.snapshot().rx.connected);
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn stop_skydive_task_is_separate_from_mic_stop() {
        let dir = TempDir::new("taskstop");
        let ui = MockUi::idle();
        ui.inner.lock().unwrap().state = UiState::TaskRunning;
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        worker.tick();
        assert_eq!(worker.snapshot().skydive.state, SkydiveState::TaskRunning);

        worker.handle_command(RuntimeCommand::StopSkydiveTask);
        assert_eq!(ui.calls(), vec!["stop_task"]);
        assert_eq!(ui.state(), UiState::Idle);
        let snapshot = worker.snapshot();
        let last = snapshot.skydive.last_result.expect("intent");
        assert_eq!(last.action, "stop_task");
    }

    #[test]
    fn mobile_lower_press_stops_a_running_task_and_releases_the_ended_session() {
        let dir = TempDir::new("mobile-task-stop");
        let ui = MockUi::idle();
        let mut config = AppConfig::default();
        assert!(config.grant_receiver_consent(MOBILE_RX, 1));
        let mut worker = worker_with(ui.clone(), MockSender::new(), config, dir.config_path());
        connect_live_rx(&mut worker, MOBILE_RX);
        press_rx_hid(&mut worker, MOBILE_RX, 1_000);
        assert_eq!(ui.state(), UiState::Listening);

        ui.set_state(UiState::TaskRunning);
        press_rx_hid(&mut worker, MOBILE_RX, 10_000);
        let snapshot = worker.snapshot();
        assert_eq!(ui.calls(), vec!["start", "stop_task"]);
        assert_eq!(snapshot.skydive.state, SkydiveState::IdleNotListening);
        assert!(snapshot.guard_warning.is_none());
        let last = snapshot.skydive.last_result.unwrap();
        assert_eq!(last.action, "stop_task");
        assert_eq!(last.result, TargetResult::Confirmed);

        // A new manually started session is not owned by this app.
        ui.set_state(UiState::Listening);
        worker.handle_command(RuntimeCommand::Shutdown);
        assert_eq!(ui.calls(), vec!["start", "stop_task", "disable_helper"]);
        assert!(worker.snapshot().guard_warning.is_none());
    }

    fn log_text(worker: &TestWorker) -> String {
        worker
            .snapshot()
            .log
            .iter()
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn enabling_the_helper_publishes_starting_then_connected() {
        let dir = TempDir::new("helper-enable");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        worker.tick();
        let before = worker.snapshot();
        assert_eq!(
            before.skydive_helper.state,
            SkydiveHelperState::Disconnected
        );
        assert!(before.skydive_helper.can_enable());

        // UAC 確認待ちの間に先に公開される「確認中」スナップショット。
        let announced = worker
            .begin_command(&RuntimeCommand::EnableSkydiveHelper)
            .expect("begin_command が確認中のスナップショットを返す");
        assert_eq!(announced.skydive_helper.state, SkydiveHelperState::Starting);
        assert!(!announced.skydive_helper.can_enable());
        assert_eq!(announced.status.attention, before.status.attention);

        worker.handle_command(RuntimeCommand::EnableSkydiveHelper);
        let after = worker.snapshot();
        assert_eq!(after.skydive_helper.state, SkydiveHelperState::Connected);
        assert_eq!(after.skydive_helper.pid, Some(4242));
        assert!(after.skydive_helper.is_connected());
        assert!(!after.skydive_helper.can_enable());
        assert!(log_text(&worker).contains("Skydive 操作ヘルパーに接続しました（PID 4242）"));
        assert_eq!(ui.calls(), vec!["enable_helper"]);

        worker.handle_command(RuntimeCommand::DisableSkydiveHelper);
        let after = worker.snapshot();
        assert_eq!(after.skydive_helper.state, SkydiveHelperState::Disconnected);
        assert!(after.skydive_helper.can_enable());
        assert!(log_text(&worker).contains("Skydive 操作ヘルパーを切断しました"));
        assert_eq!(ui.calls(), vec!["enable_helper", "disable_helper"]);
    }

    #[test]
    fn cancelled_notfound_rejected_and_failed_helper_attempts_stay_disconnected_with_guidance() {
        let cases = [
            (HelperEnableOutcome::Cancelled, "キャンセル"),
            (
                HelperEnableOutcome::NotFound,
                "このアプリ自身の実行ファイル",
            ),
            (
                HelperEnableOutcome::Rejected("identity mismatch".to_string()),
                "identity mismatch",
            ),
            (HelperEnableOutcome::Failed("boom".to_string()), "boom"),
        ];
        for (outcome, expected) in cases {
            let dir = TempDir::new("helper-fail");
            let ui = MockUi::idle();
            let mut worker = worker_with(
                ui.clone(),
                MockSender::new(),
                AppConfig::default(),
                dir.config_path(),
            );
            worker.tick();
            ui.set_enable_outcome(outcome);
            worker.handle_command(RuntimeCommand::EnableSkydiveHelper);

            let snapshot = worker.snapshot();
            assert_eq!(
                snapshot.skydive_helper.state,
                SkydiveHelperState::Disconnected,
                "失敗しても未接続のまま ({expected})"
            );
            assert!(snapshot.skydive_helper.can_enable());
            assert!(
                snapshot.skydive_helper.detail_ja.contains(expected),
                "detail: {}",
                snapshot.skydive_helper.detail_ja
            );
            let log = log_text(&worker);
            assert!(log.contains(expected), "log: {log}");
            assert!(snapshot
                .log
                .iter()
                .any(|entry| entry.level == crate::model::LogLevel::Warning));
        }
    }

    #[test]
    fn uipi_block_requires_the_helper_and_clears_once_connected() {
        let dir = TempDir::new("helper-uipi");
        let ui = MockUi::idle();
        ui.set_uipi_blocked();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        worker.tick();

        // 未接続: UIPI ブロック中なので管理者確認が必要＋WASAPI 実測を表示。
        // （受信機が無いテスト環境では readiness が NoReceiver のため、
        //  黄の誘導文そのものは model テストと smb-core テストで確認する。）
        let blocked = worker.snapshot();
        assert!(blocked.skydive_permission_required);
        assert_eq!(blocked.skydive_mic_active, Some(true));
        assert!(blocked.skydive_mic_text().contains("マイクを使っています"));
        assert_eq!(
            blocked.skydive_helper.state,
            SkydiveHelperState::Disconnected
        );

        // 接続すると権限ブロック扱いが解ける（ヘルパーが操作する）。
        worker.handle_command(RuntimeCommand::EnableSkydiveHelper);
        let connected = worker.snapshot();
        assert!(!connected.skydive_permission_required);
        assert_eq!(connected.skydive_helper.pid, Some(4242));

        // 切断すると再び管理者確認が必要に戻る。
        worker.handle_command(RuntimeCommand::DisableSkydiveHelper);
        let again = worker.snapshot();
        assert!(again.skydive_permission_required);
        assert_eq!(again.skydive_helper.state, SkydiveHelperState::Disconnected);
    }

    #[test]
    fn export_diagnostics_writes_redacted_json_without_audio() {
        let dir = TempDir::new("diag");
        let destination = dir.path.join("report.json");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        worker.handle_command(RuntimeCommand::ExportDiagnostics {
            destination: Some(destination.clone()),
        });
        assert!(destination.exists());
        let text = std::fs::read_to_string(&destination).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["schema"], "smb-diag-report/1");
        assert_eq!(value["tool"]["name"], "smb-app");
        assert!(value["audio"].is_null() || value.get("audio_samples").is_none());
        let log = worker
            .snapshot()
            .log
            .iter()
            .map(|e| e.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("匿名診断レポートを保存しました"));
    }

    #[test]
    fn startup_applies_configured_launch_shortcut_to_target() {
        let dir = TempDir::new("startup-shortcut");
        let ui = MockUi::idle();
        let worker = worker_with(
            ui,
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        let loaded = worker
            .engine()
            .target()
            .launch_shortcut()
            .map(|s| s.canonical_string());
        assert_eq!(loaded.as_deref(), Some("Ctrl+Shift+Space"));

        let cleared = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig {
                skydive_launch_shortcut: None,
                ..AppConfig::default()
            },
            dir.config_path(),
        );
        assert_eq!(cleared.engine().target().launch_shortcut(), None);
    }

    #[test]
    fn reload_config_applies_shortcut_and_reports_invalid_values() {
        let dir = TempDir::new("reload");
        let mut config = AppConfig {
            skydive_launch_shortcut: Some("Ctrl+Shift+S".to_string()),
            ..AppConfig::default()
        };
        storage::save_config(&dir.config_path(), &config).unwrap();
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        worker.handle_command(RuntimeCommand::ReloadConfig);
        let loaded = worker
            .engine()
            .target()
            .launch_shortcut()
            .map(|s| s.canonical_string());
        assert_eq!(loaded.as_deref(), Some("Ctrl+Shift+S"));
        assert_eq!(worker.snapshot().settings.shortcut_text(), "Ctrl+Shift+S");

        // 不正なショートカットは反映せず警告ログ。
        config.skydive_launch_shortcut = Some("Space".to_string());
        storage::save_config(&dir.config_path(), &config).unwrap();
        worker.handle_command(RuntimeCommand::ReloadConfig);
        let log = worker
            .snapshot()
            .log
            .iter()
            .map(|e| e.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("設定値が不正"));
        let loaded = worker
            .engine()
            .target()
            .launch_shortcut()
            .map(|s| s.canonical_string());
        assert_eq!(loaded.as_deref(), Some("Ctrl+Shift+S"));
    }

    #[test]
    fn guard_warning_can_be_dismissed() {
        let dir = TempDir::new("dismiss");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        press_short(&mut worker, 1_000);
        ui.inner.lock().unwrap().stop_effect = false;
        worker.handle_command(RuntimeCommand::Shutdown);
        assert!(worker.snapshot().guard_warning.is_some());
        worker.handle_command(RuntimeCommand::DismissGuardWarning);
        assert!(worker.snapshot().guard_warning.is_none());
    }

    // ----- 待機中の負荷（軽量信号・変化時のみ公開・やり直しの間隔） -----

    fn trigger(ui: &MockUi, helper_connected: bool) -> ObserveTrigger {
        ObserveTrigger {
            signal: LightSignal::from_snapshot(&ui.inner.lock().unwrap().current()),
            helper_connected,
        }
    }

    #[test]
    fn the_observe_schedule_reads_only_after_a_change_and_once_more_when_settled() {
        let ui = MockUi::idle();
        let mut schedule = ObserveSchedule::default();
        assert!(!schedule.take_due(0));

        // 初回は変化として扱い、少し待ってから読む。
        assert!(schedule.note_signal(1_000, trigger(&ui, false)));
        assert!(!schedule.take_due(1_000 + OBSERVE_DEBOUNCE_MS - 1));
        assert!(schedule.take_due(1_000 + OBSERVE_DEBOUNCE_MS));
        // 落ち着いた後にもう 1 回。
        assert!(!schedule.take_due(1_000 + OBSERVE_CONFIRM_MS - 1));
        assert!(schedule.take_due(1_000 + OBSERVE_CONFIRM_MS));
        assert!(!schedule.is_pending());

        // 同じ信号が何度届いても、何も予定しない。
        for now in (3_000..600_000).step_by(1_000) {
            assert!(!schedule.note_signal(now, trigger(&ui, false)));
            assert!(!schedule.take_due(now));
        }
        assert!(!schedule.is_pending());

        // 続けて起きた変化は最初の読み取り 1 回にまとめ、確認は最後の変化から数える。
        ui.set_state(UiState::Listening);
        assert!(schedule.note_signal(700_000, trigger(&ui, false)));
        // 作業中にピルの中身だけが変わると、キャプチャとウィンドウは同じ。
        ui.set_state(UiState::TaskRunning);
        assert!(!schedule.note_signal(700_050, trigger(&ui, false)));
        ui.set_state(UiState::Idle);
        assert!(schedule.note_signal(700_100, trigger(&ui, false)));
        assert!(schedule.take_due(700_000 + OBSERVE_DEBOUNCE_MS));
        assert!(!schedule.take_due(700_000 + OBSERVE_CONFIRM_MS));
        assert!(schedule.take_due(700_100 + OBSERVE_CONFIRM_MS));
        assert!(!schedule.take_due(u64::MAX));

        // ヘルパーの接続・切断も変化（読める範囲が変わる）。
        assert!(schedule.note_signal(800_000, trigger(&ui, true)));
        // 別の理由で読んだら、直近の予定はそれで足りる（確認だけ残る）。
        schedule.note_read();
        assert!(!schedule.take_due(800_000 + OBSERVE_DEBOUNCE_MS));
        assert!(schedule.take_due(800_000 + OBSERVE_CONFIRM_MS));
    }

    #[test]
    fn waiting_polls_only_the_light_signal_and_reads_the_skydive_ui_on_changes() {
        let dir = TempDir::new("light-signal");
        let ui = MockUi::idle();
        ui.enable_light_signal();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        // 起動時に 1 回読む。
        assert_eq!(ui.snapshots(), 1);

        // 200ms 周期で 5 秒: 初回の信号を変化として 2 回（直後と確認）読むだけ。
        let mut now = 10_000u64;
        let mut run = |worker: &mut TestWorker, ticks: u64| {
            for _ in 0..ticks {
                now += WORKER_TICK_INTERVAL_MS;
                worker.tick_at(now);
            }
        };
        run(&mut worker, 25);
        assert_eq!(ui.snapshots(), 3);

        // 待機 10 分（3000 周期）: Skydive の画面は 1 回も読まない。
        run(&mut worker, 3_000);
        assert_eq!(ui.snapshots(), 3);
        assert_eq!(worker.skydive_reads(), 3);
        assert_eq!(
            worker.snapshot().skydive.state,
            SkydiveState::IdleNotListening
        );

        // Skydive 側で聞き取りが始まる（キャプチャとタスクウィンドウが変わる）。
        ui.set_state(UiState::Listening);
        run(&mut worker, 15);
        assert_eq!(worker.snapshot().skydive.state, SkydiveState::Listening);
        assert_eq!(ui.snapshots(), 5);

        // また待機に戻れば 0 回。
        run(&mut worker, 3_000);
        assert_eq!(ui.snapshots(), 5);

        // 手動の再確認はすぐ読む（その後の予定は残さない）。
        worker.handle_command(RuntimeCommand::RefreshSkydive);
        assert_eq!(ui.snapshots(), 6);
        run(&mut worker, 50);
        assert_eq!(ui.snapshots(), 6);
    }

    #[test]
    fn a_start_seen_only_after_the_wait_replaces_the_warning_and_is_owned() {
        use smb_core::status::{BridgeVisualState, FeedbackKind};

        let dir = TempDir::new("late-start");
        let ui = MockUi::idle();
        ui.enable_light_signal();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        let mut now = 100_000u64;
        let mut run = |worker: &mut TestWorker, ticks: u64| {
            for _ in 0..ticks {
                now += WORKER_TICK_INTERVAL_MS;
                worker.tick_at(now);
            }
        };
        run(&mut worker, 20);

        // 下ボタン: 開始の操作はしたが、Skydive はまだ接続中（「Starting voice…」）。
        ui.inner.lock().unwrap().start_lands_in = UiState::StartingVoice;
        worker
            .engine_mut()
            .adapter_mut()
            .push_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
        run(&mut worker, 1);
        assert_eq!(ui.calls(), vec!["start"]);
        let snapshot = worker.snapshot();
        assert_eq!(
            snapshot.last_feedback.as_ref().map(|f| f.kind),
            Some(FeedbackKind::Warning)
        );
        assert_eq!(snapshot.listening_limit.remaining_ms, None);
        assert!(worker.engine().start_awaiting_confirmation());

        // 3 秒後に聞き取りが始まる（マイクボタンが「Stop Voice」になる）。ウィンドウも
        // キャプチャも変わらないので軽量信号には現れないが、切り替わりの途中は
        // 1 秒おきに読み直している。
        run(&mut worker, 10);
        // 実際の読み取りは「判定できない」。表示は猶予（2.5 秒）の間、直前の状態のまま。
        assert_eq!(worker.observed_skydive().state, SkydiveState::Unknown);
        assert_eq!(
            worker.snapshot().skydive.state,
            SkydiveState::IdleNotListening
        );
        ui.set_state(UiState::ComposerListening);
        let reads_before = ui.snapshots();
        run(&mut worker, 6);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.skydive.state, SkydiveState::Listening);
        assert_eq!(snapshot.status.state, BridgeVisualState::Listening);
        // 古い「開始を確認できませんでした」は残らない。
        let feedback = snapshot.last_feedback.expect("feedback");
        assert_eq!(feedback.kind, FeedbackKind::Done);
        assert!(!feedback.message_ja.contains("確認できません"));
        // このアプリが始めた聞き取りとして、上限時間と終了時の停止の対象になる。
        assert!(snapshot.listening_limit.remaining_ms.is_some());
        assert!(!worker.engine().start_awaiting_confirmation());
        assert!(snapshot
            .log
            .iter()
            .any(|entry| entry.message.contains("聞き取り開始を確認しました")));
        // 読み直しは 1 秒に 1 回で、落ち着いたら止まる。
        assert!(ui.snapshots() - reads_before <= 2);
        let settled = ui.snapshots();
        run(&mut worker, 500);
        assert_eq!(ui.snapshots(), settled);
        // 操作は最初の 1 回だけ。
        assert_eq!(ui.calls(), vec!["start"]);

        // ピルが出ない聞き取り中でも、もう一度押せば止められる（締め出されない）。
        worker
            .engine_mut()
            .adapter_mut()
            .push_button(lower_short("rx-1", TxSlot::Tx1, 30_000));
        run(&mut worker, 1);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        assert_eq!(ui.state(), UiState::Idle);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.skydive.state, SkydiveState::IdleNotListening);
        assert_eq!(
            snapshot.last_feedback.map(|f| f.kind),
            Some(FeedbackKind::Done)
        );
        assert_eq!(snapshot.listening_limit.remaining_ms, None);
    }

    /// 許可済み・待機中（緑）まで進めたワーカーと、200ms 周期で進める時計。
    fn ready_worker_on_virtual_clock(dir: &TempDir, ui: &MockUi) -> (TestWorker, u64) {
        ui.enable_light_signal();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        let mut now = 100_000u64;
        for _ in 0..20 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }
        (worker, now)
    }

    #[test]
    fn a_brief_unreadable_screen_during_a_transition_does_not_flash_orange() {
        use smb_core::status::BridgeVisualState;

        let dir = TempDir::new("grace-blip");
        let ui = MockUi::idle();
        let (mut worker, mut now) = ready_worker_on_virtual_clock(&dir, &ui);
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);

        // 公開されるスナップショットをすべて記録する（画面が実際に受け取るもの）。
        let shared: SharedSnapshot = Arc::new(Mutex::new(worker.snapshot()));
        let mut publisher = SnapshotPublisher::default();
        let mut shown: Vec<BridgeVisualState> = Vec::new();
        let mut step = |worker: &mut TestWorker, now: &mut u64, shown: &mut Vec<_>| {
            *now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(*now);
            if publisher.publish_if_changed(worker, &shared, &None) {
                shown.push(shared.lock().unwrap().status.state);
            }
        };
        step(&mut worker, &mut now, &mut shown);

        // Skydive 側で聞き取りが始まる途中、短い間だけ判定できない画面になる。
        ui.set_state(UiState::StartingVoice);
        for _ in 0..10 {
            step(&mut worker, &mut now, &mut shown);
            if worker.observed_skydive().state == SkydiveState::Unknown {
                break;
            }
        }
        // 実際には「判定できない」を読み取ったが、表示は緑のまま。
        assert_eq!(worker.observed_skydive().state, SkydiveState::Unknown);
        for _ in 0..3 {
            step(&mut worker, &mut now, &mut shown);
            assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);
        }
        ui.set_state(UiState::ComposerListening);
        for _ in 0..15 {
            step(&mut worker, &mut now, &mut shown);
        }
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Listening);
        // 一度もオレンジ（確認が必要）を公開していない。
        assert!(
            !shown.contains(&BridgeVisualState::NeedsAttention),
            "{shown:?}"
        );
        assert_eq!(shown.last(), Some(&BridgeVisualState::Listening));
    }

    #[test]
    fn an_unreadable_screen_that_lasts_turns_orange_after_the_grace_and_is_published() {
        use smb_core::status::BridgeVisualState;

        let dir = TempDir::new("grace-expire");
        let ui = MockUi::idle();
        let (mut worker, mut now) = ready_worker_on_virtual_clock(&dir, &ui);
        let shared: SharedSnapshot = Arc::new(Mutex::new(worker.snapshot()));
        let mut publisher = SnapshotPublisher::default();
        publisher.publish_if_changed(&worker, &shared, &None);

        // 判定できない画面のまま変わらない。読み取った時刻から 2.5 秒を数える。
        ui.set_state(UiState::StartingVoice);
        let mut unknown_since = None;
        let mut orange_at = None;
        for _ in 0..40 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
            let published = publisher.publish_if_changed(&worker, &shared, &None);
            if unknown_since.is_none() && worker.observed_skydive().state == SkydiveState::Unknown {
                unknown_since = Some(now);
            }
            let state = worker.snapshot().status.state;
            if let Some(since) = unknown_since {
                if now - since < TRANSITION_GRACE_MS {
                    // 猶予中: 直前の状態（緑）のまま。
                    assert_eq!(state, BridgeVisualState::Ready, "after {} ms", now - since);
                } else {
                    // 猶予が切れた周回で必ずオレンジになり、その周回で公開される。
                    assert_eq!(state, BridgeVisualState::NeedsAttention);
                    if orange_at.is_none() {
                        orange_at = Some(now - since);
                        assert!(
                            published,
                            "the change must be published when the grace ends"
                        );
                        assert_eq!(
                            shared.lock().unwrap().status.state,
                            BridgeVisualState::NeedsAttention
                        );
                    }
                }
            }
        }
        let orange_at = orange_at.expect("turned orange");
        assert!(
            (TRANSITION_GRACE_MS..TRANSITION_GRACE_MS + WORKER_TICK_INTERVAL_MS)
                .contains(&orange_at),
            "{orange_at}"
        );
        assert_eq!(shared.lock().unwrap().skydive.state, SkydiveState::Unknown);

        // 確定状態に戻ればすぐ反映し、次に判定できなくなったときは改めて 2.5 秒数える。
        ui.set_state(UiState::Idle);
        worker.handle_command(RuntimeCommand::RefreshSkydive);
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);
        ui.set_state(UiState::StartingVoice);
        worker.handle_command(RuntimeCommand::RefreshSkydive);
        assert_eq!(worker.observed_skydive().state, SkydiveState::Unknown);
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);
    }

    #[test]
    fn the_grace_never_applies_to_a_permission_block_or_before_any_settled_state() {
        use smb_core::status::BridgeVisualState;

        // 権限で読めない（UIPI）: 0ms でオレンジになり、管理者確認の案内が出る。
        let dir = TempDir::new("grace-uipi");
        let ui = MockUi::idle();
        let (mut worker, _) = ready_worker_on_virtual_clock(&dir, &ui);
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);
        ui.set_uipi_blocked();
        worker.handle_command(RuntimeCommand::RefreshSkydive);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.status.state, BridgeVisualState::NeedsAttention);
        assert_eq!(snapshot.skydive.state, SkydiveState::Unknown);
        assert!(snapshot.skydive_permission_required);

        // 起動直後で確定状態を一度も見ていない: 保つ状態がないので、そのまま出す。
        let dir = TempDir::new("grace-startup");
        let ui = MockUi::idle();
        ui.set_state(UiState::StartingVoice);
        let (worker, _) = ready_worker_on_virtual_clock(&dir, &ui);
        assert_eq!(worker.observed_skydive().state, SkydiveState::Unknown);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.skydive.state, SkydiveState::Unknown);
        assert_eq!(snapshot.status.state, BridgeVisualState::NeedsAttention);
    }

    #[test]
    fn a_press_during_the_grace_is_still_judged_on_a_fresh_read_and_does_nothing() {
        use smb_core::status::{BridgeVisualState, FeedbackKind};

        let dir = TempDir::new("grace-press");
        let ui = MockUi::idle();
        let (mut worker, mut now) = ready_worker_on_virtual_clock(&dir, &ui);

        // 表示は緑のまま（猶予中）だが、実際の画面は判定できない。
        ui.set_state(UiState::StartingVoice);
        worker.handle_command(RuntimeCommand::RefreshSkydive);
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);
        assert_eq!(worker.observed_skydive().state, SkydiveState::Unknown);

        // このとき下ボタンを押しても、その場で読み直した結果（判定不能）に従い、
        // 何も操作しない。表示の猶予は判定に使われない。
        worker
            .engine_mut()
            .adapter_mut()
            .push_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
        now += WORKER_TICK_INTERVAL_MS;
        worker.tick_at(now);
        assert!(ui.calls().is_empty(), "{:?}", ui.calls());
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.skydive.state, SkydiveState::Unknown);
        assert_eq!(snapshot.status.state, BridgeVisualState::NeedsAttention);
        assert_eq!(
            worker.transition,
            Some((
                now + TRANSITION_FOLLOW_MS,
                now + TRANSITION_REREAD_INTERVAL_MS
            ))
        );
        let feedback = snapshot.last_feedback.expect("feedback");
        assert_eq!(feedback.kind, FeedbackKind::NothingDone);
        assert_eq!(
            feedback.reason,
            Some(smb_core::status::NoActionReason::TargetStateUnknown)
        );
    }

    #[test]
    fn rereading_a_screen_that_stays_unreadable_is_bounded() {
        let dir = TempDir::new("transition-bound");
        let ui = MockUi::idle();
        ui.enable_light_signal();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        let mut now = 100_000u64;
        let mut run = |worker: &mut TestWorker, ticks: u64| {
            for _ in 0..ticks {
                now += WORKER_TICK_INTERVAL_MS;
                worker.tick_at(now);
            }
        };
        run(&mut worker, 20);
        let before = ui.snapshots();

        // 判定できない画面のまま変わらない（例: 未対応の音声状態が続く）。
        ui.set_state(UiState::StartingVoice);
        run(&mut worker, 1_500);
        let reads = ui.snapshots() - before;
        // 変化の直後の 2 回と、1 秒おきの読み直しが上限（20 秒）まで。その後は 0 回。
        let limit = 2 + TRANSITION_FOLLOW_MS / TRANSITION_REREAD_INTERVAL_MS + 1;
        assert!((3..=limit as usize).contains(&reads), "{reads}");
        let settled = ui.snapshots();
        run(&mut worker, 3_000);
        assert_eq!(ui.snapshots(), settled);

        // 権限で読めない（UIPI）場合は、読み直しの対象にしない。
        ui.set_uipi_blocked();
        run(&mut worker, 10);
        let blocked = ui.snapshots();
        run(&mut worker, 500);
        assert_eq!(ui.snapshots(), blocked);
    }

    #[test]
    fn a_target_without_a_light_signal_is_still_read_on_the_interval() {
        let dir = TempDir::new("no-light-signal");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        let before = ui.snapshots();
        let mut now = 10_000u64;
        for _ in 0..50 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }
        // 10 秒で約 10 回（軽量信号がない対象は、状態を読む以外に知る方法がない）。
        let reads = ui.snapshots() - before;
        assert!((9..=11).contains(&reads), "{reads}");
        // Skydive 側の変化も次の周期で反映される。
        ui.set_state(UiState::Listening);
        for _ in 0..6 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }
        assert_eq!(worker.snapshot().skydive.state, SkydiveState::Listening);
    }

    #[test]
    fn an_idle_worker_publishes_nothing_and_a_change_is_published_once() {
        let dir = TempDir::new("publish");
        let ui = MockUi::idle();
        ui.enable_light_signal();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        let shared: SharedSnapshot = Arc::new(Mutex::new(worker.snapshot()));
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let notifier: Option<UpdateNotifier> = Some(Box::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let published = || hits.load(std::sync::atomic::Ordering::SeqCst);
        let mut publisher = SnapshotPublisher::default();

        // 最初の 1 回は必ず公開する。
        assert!(publisher.publish_if_changed(&worker, &shared, &notifier));
        assert_eq!(published(), 1);

        // 待機中（5Hz で 1 分）: 表示は変わらないので 1 回も公開しない。
        let mut now = 10_000u64;
        let mut after_settling = None;
        for tick in 0..300 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
            publisher.publish_if_changed(&worker, &shared, &notifier);
            if tick == 20 {
                after_settling = Some(published());
            }
        }
        assert_eq!(Some(published()), after_settling);
        assert_eq!(published(), 1);

        // 設定の変更は 1 回だけ公開され、共有スナップショットに入る。
        worker.handle_command(RuntimeCommand::SetDryRun(true));
        assert!(publisher.publish_if_changed(&worker, &shared, &notifier));
        assert!(!publisher.publish_if_changed(&worker, &shared, &notifier));
        assert_eq!(published(), 2);
        assert!(shared.lock().unwrap().dry_run);

        // ログが 1 行増えただけでも公開する（容量いっぱいでも番号で分かる）。
        worker.push_log(false, "テスト");
        assert!(publisher.publish_if_changed(&worker, &shared, &notifier));
        assert_eq!(
            shared.lock().unwrap().log.last().map(|e| e.message.clone()),
            Some("テスト".to_string())
        );

        // Skydive 側の変化も公開される。
        ui.set_state(UiState::Listening);
        let before = published();
        for _ in 0..15 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
            publisher.publish_if_changed(&worker, &shared, &notifier);
        }
        assert!(published() > before);
        assert_eq!(
            shared.lock().unwrap().skydive.state,
            SkydiveState::Listening
        );

        // 途中経過を別に公開した後は、同じ内容でも公開する。
        publisher.force_next();
        assert!(publisher.publish_if_changed(&worker, &shared, &notifier));
    }

    #[test]
    fn remaining_time_counts_as_a_change_only_when_the_shown_second_changes() {
        assert_eq!(shown_seconds_ms(None), None);
        assert_eq!(shown_seconds_ms(Some(0)), Some(0));
        assert_eq!(shown_seconds_ms(Some(29_001)), Some(30_000));
        assert_eq!(shown_seconds_ms(Some(29_999)), Some(30_000));
        assert_eq!(shown_seconds_ms(Some(29_000)), Some(29_000));
        assert_eq!(shown_seconds_ms(Some(u64::MAX)), Some(u64::MAX));
    }

    #[test]
    fn a_failed_retry_waits_longer_each_time_instead_of_every_tick() {
        let mut backoff = RetryBackoff::default();
        assert!(backoff.ready(0));
        // 失敗後は待ち時間が過ぎるまで試さない（200ms 周期で連発しない）。
        assert_eq!(backoff.failed(1_000), 5_000);
        let attempts = (1_000..6_000)
            .step_by(WORKER_TICK_INTERVAL_MS as usize)
            .filter(|now| backoff.ready(*now))
            .count();
        assert_eq!(attempts, 0);
        assert!(backoff.ready(6_000));
        // 倍々に延び、上限で止まる。
        assert_eq!(backoff.failed(6_000), 10_000);
        assert_eq!(backoff.failed(16_000), 20_000);
        for _ in 0..80 {
            assert!(backoff.failed(0) <= RetryBackoff::MAX_DELAY_MS);
        }
        assert_eq!(backoff.failed(0), RetryBackoff::MAX_DELAY_MS);
        assert!(!backoff.ready(RetryBackoff::MAX_DELAY_MS - 1));
        // 成功・不要になったら、次は待たずに試せる。
        backoff.reset();
        assert!(backoff.ready(0));
        assert_eq!(backoff.failed(0), RetryBackoff::FIRST_DELAY_MS);
    }

    #[test]
    fn spawned_worker_publishes_snapshot_and_shuts_down_cleanly() {
        let dir = TempDir::new("spawn");
        let config_path = dir.config_path();
        let notifier_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits = Arc::clone(&notifier_hits);
        let notifier: UpdateNotifier = Box::new(move || {
            hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let target = SkydiveController::new(MockUi::idle(), MockSender::new(), ExecutionMode::Live)
            .with_settle_policy(smb_skydive::SettlePolicy::immediate());
        let options = WorkerOptions {
            config: AppConfig::default(),
            config_path: config_path.clone(),
            autostart_enabled: false,
            dry_run: false,
            diagnostic_mode: DiagnosticMode::Normal,
            startup_notice: None,
        };
        let handle = spawn_worker(
            MockReceiverAdapter::new(),
            target,
            FixedProbe::unbound_bulk(),
            Box::new(InMemoryAutoStart::default()),
            options,
            Some(notifier),
        );
        let snapshot = handle.snapshot();
        assert_eq!(snapshot.detection.bulk.state, DetectionState::NotBound);
        assert!(notifier_hits.load(std::sync::atomic::Ordering::SeqCst) >= 1);
        assert!(snapshot.master_enabled);
        assert!(handle.try_send(RuntimeCommand::SetDryRun(true)));
        // 反映を待つ。
        let mut applied = false;
        for _ in 0..100 {
            if handle.snapshot().dry_run {
                applied = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(applied, "command was not applied in time");
        assert!(handle.try_send(RuntimeCommand::SetSmartSinglePress(false)));
        handle.shutdown();
        assert!(config_path.exists());
        let loaded = storage::load_config(&config_path);
        assert!(loaded.config.master_enabled);
        // 終了通知がログに残っている（共有スナップショット経由では取れないのでファイルで確認）。
        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(raw.contains("\"master_enabled\": true"));
    }

    /// 実機ライブアダプタが報告する標準 RX（VID 0x2CA3 / PID 0x4015）の HID パス。
    const STD_RX: &str = r"\\?\hid#vid_2ca3&pid_4015&mi_03&col01#test";
    /// 実機ライブアダプタが報告するモバイル RX（VID 0x2CA3 / PID 0x4011）の HID パス。
    const MOBILE_RX: &str = r"\\?\HID#VID_2CA3&PID_4011&MI_00&COL01#mobile";
    const OTHER_VENDOR_RX: &str = r"\\?\hid#vid_1234&pid_4011&mi_00&col01#other-vendor";

    fn connect_live_rx(worker: &mut TestWorker, rx: &str) {
        worker.engine_mut().adapter_mut().connect_receiver(rx, None);
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.tick();
    }

    // ----- M1 Wave 1: 受信機単位の許可・フィードバック・テレメトリ -----

    const CONSENT_RX: &str = "hid#vid_2ca3&pid_4015&mi_03&col01#consent";

    fn enabled_config() -> AppConfig {
        AppConfig {
            master_enabled: true,
            ..AppConfig::default()
        }
    }

    fn saved_config(dir: &TempDir) -> AppConfig {
        storage::load_config(&dir.config_path()).config
    }

    #[test]
    fn press_to_consent_is_saved_and_survives_resume_and_restart() {
        use smb_core::status::{BridgeVisualState, FeedbackKind, NoActionReason};

        let dir = TempDir::new("consent");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, CONSENT_RX);

        // 許可前: 押しても何もせず、理由が届く。緑にはならない。
        let snapshot = worker.snapshot();
        assert!(snapshot.consent.can_begin);
        assert!(!snapshot.consent.has_consent);
        assert_ne!(snapshot.status.state, BridgeVisualState::Ready);
        press_rx_hid(&mut worker, CONSENT_RX, 1_000);
        assert!(ui.calls().is_empty());
        assert_eq!(
            worker.snapshot().last_feedback.and_then(|f| f.reason),
            Some(NoActionReason::NeedsConsent)
        );

        // 「下ボタンを押して許可」: 最初の押下は許可だけで、Skydive を操作しない。
        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        let snapshot = worker.snapshot();
        assert!(snapshot.consent.pending);
        assert!(snapshot.consent.pending_remaining_ms.is_some());
        press_rx_hid(&mut worker, CONSENT_RX, 10_000);
        assert!(ui.calls().is_empty());
        let snapshot = worker.snapshot();
        assert!(!snapshot.consent.pending);
        assert!(snapshot.consent.has_consent);
        assert!(snapshot.consent.button_control);
        assert_eq!(
            snapshot.last_feedback.map(|f| f.kind),
            Some(FeedbackKind::ConsentGranted)
        );
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);
        assert_eq!(
            snapshot.tx_cards[0].identity,
            crate::model::IdentityBadge::ReceiverConsent
        );
        // 許可はその場で設定ファイルへ保存される。
        assert!(saved_config(&dir).receiver_button_control(CONSENT_RX));

        // 次の押下から Skydive を操作できる。
        press_rx_hid(&mut worker, CONSENT_RX, 20_000);
        assert_eq!(ui.calls(), vec!["start"]);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.status.state, BridgeVisualState::Listening);
        assert!(snapshot.listening_limit.remaining_ms.is_some());

        // スリープ復帰: アプリ所有の聞き取りは止めるが、許可は消えない。
        let adapter = worker.engine_mut().adapter_mut();
        adapter.push_event(AdapterEvent::ReceiverDisconnected {
            rx_instance_id: CONSENT_RX.to_string(),
        });
        adapter.push_event(AdapterEvent::ReceiverConnected {
            rx_instance_id: CONSENT_RX.to_string(),
            rx_serial: None,
        });
        worker.handle_command(RuntimeCommand::PowerResume);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        let snapshot = worker.snapshot();
        assert!(snapshot.consent.button_control);
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);
        press_rx_hid(&mut worker, CONSENT_RX, 30_000);
        assert_eq!(ui.calls(), vec!["start", "stop", "start"]);
        press_rx_hid(&mut worker, CONSENT_RX, 40_000);
        assert_eq!(ui.calls(), vec!["start", "stop", "start", "stop"]);
        drop(worker);

        // アプリ再起動: 保存された設定だけで、再び押せる。
        let ui = MockUi::idle();
        let mut restarted = worker_with(
            ui.clone(),
            MockSender::new(),
            saved_config(&dir),
            dir.config_path(),
        );
        connect_live_rx(&mut restarted, CONSENT_RX);
        assert!(restarted.snapshot().consent.button_control);
        press_rx_hid(&mut restarted, CONSENT_RX, 1_000);
        assert_eq!(ui.calls(), vec!["start"]);
    }

    #[test]
    fn receiver_switch_and_revoke_are_explicit_and_saved() {
        use smb_core::status::NoActionReason;

        let dir = TempDir::new("consent-switch");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, CONSENT_RX);

        // 許可がない受信機ではスイッチだけで有効にできない。
        worker.handle_command(RuntimeCommand::SetReceiverButtonControl(true));
        assert!(!worker.snapshot().consent.has_consent);
        assert!(saved_config(&dir).receiver_consents.is_empty());

        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        worker.handle_command(RuntimeCommand::CancelPressToConsent);
        assert!(!worker.snapshot().consent.pending);
        press_rx_hid(&mut worker, CONSENT_RX, 1_000);
        assert!(!worker.snapshot().consent.has_consent);

        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        press_rx_hid(&mut worker, CONSENT_RX, 10_000);
        assert!(worker.snapshot().consent.button_control);

        // オフ: 押しても何もせず理由が届く。記録は残り、保存される。
        worker.handle_command(RuntimeCommand::SetReceiverButtonControl(false));
        let snapshot = worker.snapshot();
        assert!(snapshot.consent.has_consent);
        assert!(!snapshot.consent.button_control);
        assert_eq!(snapshot.tx_cards[0].mode, TxMode::Normal);
        let saved = saved_config(&dir);
        assert!(saved.receiver_consent(CONSENT_RX).is_some());
        assert!(!saved.receiver_button_control(CONSENT_RX));
        press_rx_hid(&mut worker, CONSENT_RX, 20_000);
        assert!(ui.calls().is_empty());
        assert_eq!(
            worker.snapshot().last_feedback.and_then(|f| f.reason),
            Some(NoActionReason::ButtonControlOff)
        );

        // 既存の TX1 のモード切替は同じスイッチとして働く（押し直しは不要）。
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert!(worker.snapshot().consent.button_control);
        assert!(saved_config(&dir).receiver_button_control(CONSENT_RX));
        assert!(worker.engine().config().tx_profiles.is_empty());
        press_rx_hid(&mut worker, CONSENT_RX, 30_000);
        assert_eq!(ui.calls(), vec!["start"]);

        // 取り消し: アプリ所有の聞き取りを止め、記録を消して保存する。
        worker.handle_command(RuntimeCommand::RevokeReceiverConsent);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        let snapshot = worker.snapshot();
        assert!(!snapshot.consent.has_consent);
        assert!(snapshot.consent.can_begin);
        assert!(saved_config(&dir).receiver_consents.is_empty());
        press_rx_hid(&mut worker, CONSENT_RX, 40_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
    }

    #[test]
    fn reloading_a_missing_broken_or_older_config_never_revokes_consent() {
        let dir = TempDir::new("consent-reload");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, CONSENT_RX);
        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        press_rx_hid(&mut worker, CONSENT_RX, 1_000);
        assert!(worker.snapshot().consent.button_control);

        // 壊れたファイル（既定値へフォールバック）。
        std::fs::write(dir.config_path(), "{ this is not json").expect("write");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.snapshot().consent.button_control);

        // ファイルが無い。
        std::fs::remove_file(dir.config_path()).expect("remove");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.snapshot().consent.button_control);

        // 許可の項目を知らない古い版が保存したファイル。
        std::fs::write(
            dir.config_path(),
            r#"{"master_enabled":true,"tx_profiles":{},"double_tap_window_ms":350}"#,
        )
        .expect("write");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        let snapshot = worker.snapshot();
        assert!(snapshot.consent.has_consent);
        assert!(snapshot.consent.button_control);
        assert_eq!(snapshot.listening_limit.max_minutes, Some(10));

        // ファイルに書かれている受信機の OFF は反映する（記録は残す）。
        let mut edited = worker.engine().config().clone();
        assert!(edited.set_receiver_button_control(CONSENT_RX, false));
        edited.max_listening_minutes = Some(5);
        storage::save_config(&dir.config_path(), &edited).expect("save");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        let snapshot = worker.snapshot();
        assert!(snapshot.consent.has_consent);
        assert!(!snapshot.consent.button_control);
        assert_eq!(snapshot.listening_limit.max_minutes, Some(5));

        // ファイルにだけある受信機の許可は作らない。
        let mut forged = worker.engine().config().clone();
        assert!(forged.grant_receiver_consent("some-other-receiver", 1));
        storage::save_config(&dir.config_path(), &forged).expect("save");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker
            .engine()
            .config()
            .receiver_consent("some-other-receiver")
            .is_none());
    }

    #[test]
    fn a_refused_press_always_says_why_nothing_happened() {
        use smb_core::status::{BridgeVisualState, FeedbackKind, NextPress, NoActionReason};

        // Skydive が起動しておらず、起動ショートカットも未設定。
        let dir = TempDir::new("refused");
        let ui = MockUi::idle();
        ui.inner.lock().unwrap().state = UiState::NotRunning;
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig {
                skydive_launch_shortcut: None,
                ..enabled_config()
            },
            dir.config_path(),
        );
        connect_live_rx(&mut worker, CONSENT_RX);
        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        press_rx_hid(&mut worker, CONSENT_RX, 1_000);
        let before = worker.snapshot();
        assert_ne!(before.status.state, BridgeVisualState::Ready);
        assert_eq!(before.status.next_press, NextPress::Nothing);
        press_rx_hid(&mut worker, CONSENT_RX, 10_000);
        assert!(ui.calls().is_empty());
        let feedback = worker.snapshot().last_feedback.expect("feedback");
        assert_eq!(feedback.kind, FeedbackKind::NothingDone);
        assert_eq!(feedback.reason, Some(NoActionReason::LaunchShortcutMissing));
        assert!(feedback.message_ja.contains("何もしませんでした"));
        assert!(feedback.message_ja.contains("起動ショートカット"));

        // Dry-Run: 状態は読めているが、実際の操作はしない。
        ui.inner.lock().unwrap().state = UiState::Idle;
        worker.handle_command(RuntimeCommand::SetDryRun(true));
        worker.handle_command(RuntimeCommand::RefreshSkydive);
        let before = worker.snapshot();
        assert_ne!(before.status.state, BridgeVisualState::Ready);
        assert_eq!(before.status.next_press, NextPress::Nothing);
        press_rx_hid(&mut worker, CONSENT_RX, 20_000);
        assert!(ui.calls().is_empty());
        let feedback = worker.snapshot().last_feedback.expect("feedback");
        assert_eq!(feedback.kind, FeedbackKind::NothingDone);
        assert_eq!(feedback.reason, Some(NoActionReason::DryRun));
        assert!(feedback.message_ja.contains("何もしませんでした"));

        // Live に戻すと、同じ押下で聞き取りが始まる。
        worker.handle_command(RuntimeCommand::SetDryRun(false));
        press_rx_hid(&mut worker, CONSENT_RX, 30_000);
        assert_eq!(ui.calls(), vec!["start"]);
        assert_eq!(
            worker.snapshot().last_feedback.map(|f| f.kind),
            Some(FeedbackKind::Done)
        );
    }

    #[test]
    fn listening_limit_setting_is_normalized_and_saved() {
        let dir = TempDir::new("limit");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        assert_eq!(worker.snapshot().listening_limit.max_minutes, Some(10));
        worker.handle_command(RuntimeCommand::SetMaxListeningMinutes(Some(3)));
        assert_eq!(worker.snapshot().listening_limit.max_minutes, Some(3));
        assert_eq!(saved_config(&dir).max_listening_minutes, Some(3));
        worker.handle_command(RuntimeCommand::SetMaxListeningMinutes(Some(0)));
        assert_eq!(worker.snapshot().listening_limit.max_minutes, None);
        assert_eq!(saved_config(&dir).max_listening_minutes, None);
    }

    #[test]
    fn battery_telemetry_reaches_the_snapshot_and_is_dropped_on_unplug() {
        let dir = TempDir::new("telemetry");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        listening_setup(&mut worker);
        assert!(worker.snapshot().tx_cards[0].battery.is_none());

        worker
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::TransmitterTelemetry {
                rx_instance_id: "rx-1".to_string(),
                telemetry: vec![smb_core::telemetry::TxTelemetry {
                    slot: TxSlot::Tx1,
                    battery_gauge_raw: Some(4),
                    charging: false,
                    muted: false,
                    recording: false,
                    noise_cancelling: true,
                    gain_db: 0,
                }],
            });
        worker.tick();
        let snapshot = worker.snapshot();
        assert_eq!(
            snapshot.tx_cards[0].battery,
            Some(crate::model::BatteryView {
                gauge_raw: Some(4),
                charging: false,
            })
        );
        assert!(snapshot.tx_cards[1].battery.is_none());

        worker
            .engine_mut()
            .adapter_mut()
            .disconnect_receiver("rx-1");
        worker.tick();
        assert!(worker.snapshot().tx_cards[0].battery.is_none());
    }

    #[test]
    fn observed_idle_state_clears_the_stop_unconfirmed_alert() {
        use smb_core::status::BridgeVisualState;

        let dir = TempDir::new("alert");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, CONSENT_RX);
        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        press_rx_hid(&mut worker, CONSENT_RX, 1_000);
        press_rx_hid(&mut worker, CONSENT_RX, 10_000);
        assert_eq!(ui.calls(), vec!["start"]);

        // 停止を押したが、画面は聞き取り中のまま（確認できない）→ 赤の警告。
        ui.inner.lock().unwrap().stop_effect = false;
        press_rx_hid(&mut worker, CONSENT_RX, 20_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        assert_eq!(
            worker.snapshot().status.state,
            BridgeVisualState::StopUnconfirmedAlert
        );

        // 聞き取りが止まったと観測できたら、警告は自動で消える。
        ui.inner.lock().unwrap().state = UiState::Idle;
        worker.refresh_skydive_now();
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Ready);
    }

    fn press_rx_hid(worker: &mut TestWorker, rx: &str, at_ms: u64) {
        worker
            .engine_mut()
            .adapter_mut()
            .push_button(RawButtonEvent {
                rx_instance_id: rx.to_string(),
                tx_slot: None,
                button: ButtonKind::LowerLink,
                action: RawButtonAction::ShortPress,
                timestamp_ms: at_ms,
                evidence: EventEvidence::Hid,
            });
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.tick();
    }

    #[test]
    fn button_presses_drive_the_page_feedback_without_touching_judgement() {
        let dir = TempDir::new("press-feedback");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, STD_RX);
        assert_eq!(worker.snapshot().press_seq, 0);

        // 個体を帰属できない入力: 反応はするが、どの TX にも紐付けない。
        press_rx_hid(&mut worker, STD_RX, 1_000);
        let snapshot = worker.snapshot();
        assert_eq!((snapshot.press_seq, snapshot.press_tx), (1, None));

        worker.handle_command(RuntimeCommand::ReconfirmAndRegister { slot: TxSlot::Tx1 });
        worker.tick();
        assert_eq!(worker.snapshot().press_seq, 1);
        let tx_id = worker.snapshot().tx_cards[0].tx_id.clone();
        assert!(tx_id.is_some());

        // 通常モードの TX はゲートで拒否される。
        press_rx_hid(&mut worker, STD_RX, 2_000);
        let snapshot = worker.snapshot();
        assert_eq!((snapshot.press_seq, snapshot.press_tx), (2, None));

        worker.handle_command(RuntimeCommand::SetTxMode {
            slot: TxSlot::Tx1,
            mode: TxMode::Skydive,
        });
        press_rx_hid(&mut worker, STD_RX, 3_000);
        let snapshot = worker.snapshot();
        assert_eq!((snapshot.press_seq, snapshot.press_tx), (3, tx_id));
    }

    #[test]
    fn standard_receiver_connection_verifies_short_press_and_offers_manual_registration() {
        let dir = TempDir::new("std-rx");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Unverified
        );
        connect_live_rx(&mut worker, STD_RX);
        let snapshot = worker.snapshot();
        assert!(snapshot.rx.connected);
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Verified
        );
        // 二連続押下は実機未確認のまま（短押しのみ）。
        assert_eq!(
            worker.engine().capabilities().lower_double_press,
            SupportState::Unverified
        );
        assert!(snapshot.rx_manual_registration_available);
        assert!(snapshot.tx_cards[0].can_reconfirm_register);
        assert!(!snapshot.tx_cards[0].can_toggle_mode);
        assert!(!snapshot.tx_cards[1].can_reconfirm_register);
    }

    #[test]
    fn mobile_receiver_pid_4011_verifies_short_press_and_fires_after_consent() {
        use smb_core::status::{BridgeVisualState, FeedbackKind, NoActionReason};

        let dir = TempDir::new("mobile-rx");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Unverified
        );
        connect_live_rx(&mut worker, MOBILE_RX);
        let snapshot = worker.snapshot();
        assert!(snapshot.rx.connected);
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Verified
        );
        // 二連続押下は実機未確認のまま（短押しのみ）。
        assert_eq!(
            worker.engine().capabilities().lower_double_press,
            SupportState::Unverified
        );

        // 許可前: 押しても何もせず、理由が届く。
        press_rx_hid(&mut worker, MOBILE_RX, 1_000);
        assert!(ui.calls().is_empty());
        assert_eq!(
            worker.snapshot().last_feedback.and_then(|f| f.reason),
            Some(NoActionReason::NeedsConsent)
        );

        // 「下ボタンを押して許可」: 最初の押下は許可だけで、Skydive を操作しない。
        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        press_rx_hid(&mut worker, MOBILE_RX, 10_000);
        assert!(ui.calls().is_empty());
        let snapshot = worker.snapshot();
        assert!(snapshot.consent.has_consent);
        assert!(snapshot.consent.button_control);
        assert_eq!(
            snapshot.last_feedback.map(|f| f.kind),
            Some(FeedbackKind::ConsentGranted)
        );
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);

        // 次の押下から Skydive を操作できる（モバイル RX でも短押しが発火する）。
        press_rx_hid(&mut worker, MOBILE_RX, 20_000);
        assert_eq!(ui.calls(), vec!["start"]);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.status.state, BridgeVisualState::Listening);
        // 次の押下で止まる。
        press_rx_hid(&mut worker, MOBILE_RX, 30_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
    }

    #[test]
    fn non_dji_receiver_stays_unverified_and_cannot_grant_consent() {
        use smb_core::status::NoActionReason;

        let dir = TempDir::new("unknown-rx");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, OTHER_VENDOR_RX);
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Unverified
        );
        assert_eq!(
            worker.engine().capabilities().lower_double_press,
            SupportState::Unverified
        );
        assert!(!is_dji_short_press_rx_instance(OTHER_VENDOR_RX));
        press_rx_hid(&mut worker, OTHER_VENDOR_RX, 1_000);
        assert!(ui.calls().is_empty());
        assert_eq!(
            worker.snapshot().last_feedback.and_then(|f| f.reason),
            Some(NoActionReason::NeedsConsent)
        );
        // 未確認の受信機には下ボタン操作を許可できない。
        worker.handle_command(RuntimeCommand::BeginPressToConsent);
        assert!(!worker.snapshot().consent.pending);
        press_rx_hid(&mut worker, OTHER_VENDOR_RX, 10_000);
        assert!(!worker.snapshot().consent.has_consent);
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn other_dji_products_require_their_own_hid_consent() {
        for rx in [
            r"\\?\HID#VID_2CA3&PID_4115&MI_05&COL01#4ch",
            r"\\?\HID#VID_2CA3&PID_4010&MI_01&COL02#another",
        ] {
            let dir = TempDir::new("compatible-rx");
            let ui = MockUi::idle();
            let mut config = enabled_config();
            assert!(config.grant_receiver_consent(MOBILE_RX, 1));
            let mut worker = worker_with(ui.clone(), MockSender::new(), config, dir.config_path());
            connect_live_rx(&mut worker, rx);
            assert_eq!(
                worker.snapshot().rx.kind,
                crate::model::RxKind::CompatibleDji
            );
            assert!(!worker.snapshot().consent.has_consent);
            assert!(worker.snapshot().consent.can_begin);
            assert_eq!(
                worker.engine().capabilities().lower_short_press,
                SupportState::Verified
            );
            assert!(worker
                .engine_mut()
                .register_rx_manual_binding(rx, "TX")
                .is_err());
            press_rx_hid(&mut worker, rx, 1_000);
            assert!(ui.calls().is_empty());

            worker.handle_command(RuntimeCommand::BeginPressToConsent);
            let fake = lower_short(rx, TxSlot::Tx1, 2_000);
            worker.engine_mut().handle_button(RawButtonEvent {
                tx_slot: None,
                ..fake
            });
            assert!(!worker.snapshot().consent.has_consent);
            press_rx_hid(&mut worker, rx, 10_000);
            assert!(worker.snapshot().consent.has_consent);
            assert!(ui.calls().is_empty());
            press_rx_hid(&mut worker, rx, 20_000);
            assert_eq!(ui.calls(), vec!["start"]);
            worker.handle_command(RuntimeCommand::SetReceiverButtonControl(false));
            assert_eq!(ui.calls(), vec!["start", "stop"]);
            press_rx_hid(&mut worker, rx, 30_000);
            assert_eq!(ui.calls(), vec!["start", "stop"]);
        }
    }

    #[test]
    fn switching_from_mobile_to_unverified_receiver_does_not_carry_over_short_press() {
        use smb_core::status::NoActionReason;

        let dir = TempDir::new("rx-swap");
        let ui = MockUi::idle();
        let mut config = enabled_config();
        assert!(config.grant_receiver_consent(OTHER_VENDOR_RX, 1));
        let mut worker = worker_with(ui.clone(), MockSender::new(), config, dir.config_path());
        connect_live_rx(&mut worker, MOBILE_RX);
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Verified
        );

        // 抜き差しと押下が同じ読み取りに入っても、受信機の許可は引き継がない。
        let adapter = worker.engine_mut().adapter_mut();
        adapter.disconnect_receiver(MOBILE_RX);
        adapter.connect_receiver(OTHER_VENDOR_RX, None);
        press_rx_hid(&mut worker, OTHER_VENDOR_RX, 10_000);
        assert_eq!(worker.engine().sole_receiver(), Some(OTHER_VENDOR_RX));
        assert!(worker.snapshot().consent.button_control);
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Unverified
        );
        assert_eq!(
            worker.snapshot().last_feedback.and_then(|f| f.reason),
            Some(NoActionReason::CapabilityUnverified)
        );
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn zero_driver_manual_rx_binding_fires_only_while_bound() {
        let dir = TempDir::new("rx-manual");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, STD_RX);

        // 未登録のままの RX 単位 HID 入力は（TX 観測も手動登録もないので）発火しない。
        press_rx_hid(&mut worker, STD_RX, 1_000);
        assert!(ui.calls().is_empty());

        // ユーザーが TX1 で「手動登録」を明示実行する。
        worker.handle_command(RuntimeCommand::ReconfirmAndRegister { slot: TxSlot::Tx1 });
        let snapshot = worker.snapshot();
        assert!(matches!(
            snapshot.tx_cards[0].identity,
            crate::model::IdentityBadge::ManualVerified { .. }
        ));
        assert!(snapshot.tx_cards[0].can_toggle_mode);
        assert!(snapshot.tx_cards[0].can_clear_binding);
        assert!(!snapshot.rx_manual_registration_available);
        assert!(snapshot.rx_manual_binding.is_some());

        // TX1 を Skydive に切り替える（master 有効・このワーカーは Dry-Run 解除）。
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Skydive);
        press_rx_hid(&mut worker, STD_RX, 2_000);
        assert_eq!(ui.calls(), vec!["start"]);
        assert_eq!(ui.state(), UiState::Listening);

        // Dry-Run に戻すと実操作は呼ばれない（トグル連動）。
        worker.handle_command(RuntimeCommand::StopSkydiveTask);
        worker.handle_command(RuntimeCommand::SetDryRun(true));
        assert!(worker.snapshot().dry_run);
        let calls_before_dry_run = ui.calls().len();
        press_rx_hid(&mut worker, STD_RX, 3_000);
        assert_eq!(ui.calls().len(), calls_before_dry_run);

        // 抜去で手動登録が解除され、以降の RX 単位入力では発火しない。
        worker.handle_command(RuntimeCommand::SetDryRun(false));
        worker
            .engine_mut()
            .adapter_mut()
            .disconnect_receiver(STD_RX);
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker.tick();
        let snapshot = worker.snapshot();
        assert!(!snapshot.rx.connected);
        assert!(snapshot.rx_manual_binding.is_none());
        assert!(!matches!(
            snapshot.tx_cards[0].identity,
            crate::model::IdentityBadge::ManualVerified { .. }
        ));
        let calls_before_unplug = ui.calls().len();
        press_rx_hid(&mut worker, STD_RX, 4_000);
        assert_eq!(ui.calls().len(), calls_before_unplug);
    }

    #[test]
    fn double_press_confirmation_toggle_drives_capability_and_persists() {
        let dir = TempDir::new("double");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        assert_eq!(
            worker.engine().capabilities().lower_double_press,
            SupportState::Unverified
        );
        assert!(!worker.snapshot().settings.double_press_verified);

        worker.handle_command(RuntimeCommand::ToggleDoublePressVerified);
        assert_eq!(
            worker.engine().capabilities().lower_double_press,
            SupportState::Verified
        );
        assert!(worker.snapshot().settings.double_press_verified);
        assert!(worker
            .snapshot()
            .settings
            .double_tap_text()
            .contains("実機確認済み"));
        let loaded = storage::load_config(&dir.config_path());
        assert!(loaded.config.double_press_verified);

        worker.handle_command(RuntimeCommand::SetDoublePressVerified(false));
        assert_eq!(
            worker.engine().capabilities().lower_double_press,
            SupportState::Unverified
        );
        assert!(!worker.snapshot().settings.double_press_verified);
        assert!(worker
            .snapshot()
            .settings
            .double_tap_text()
            .contains("未確認"));
        let loaded = storage::load_config(&dir.config_path());
        assert!(!loaded.config.double_press_verified);
    }

    #[test]
    fn smart_single_press_toggles_persist_and_volume_suppression_is_automatic_in_mock_path() {
        let dir = TempDir::new("c4-toggles");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );

        // 既定値: スマート1回押し ON / 音量アップ抑止は設定なしで自動（常に true）。
        assert!(worker.snapshot().settings.smart_single_press);
        assert!(worker
            .snapshot()
            .settings
            .smart_single_press_text()
            .contains("ON"));
        assert!(worker.engine().config().suppress_dji_volume_up);

        // スマート1回押し: UI トグルで即時反映・エンジン設定・永続化。
        worker.handle_command(RuntimeCommand::ToggleSmartSinglePress);
        assert!(!worker.snapshot().settings.smart_single_press);
        assert!(!worker.engine().config().smart_single_press);
        assert!(worker
            .snapshot()
            .log
            .iter()
            .any(|entry| entry.message.contains("「1回押しで起動と開始」を OFF")));
        let loaded = storage::load_config(&dir.config_path());
        assert!(!loaded.config.smart_single_press);

        worker.handle_command(RuntimeCommand::SetSmartSinglePress(true));
        assert!(worker.snapshot().settings.smart_single_press);
        assert!(worker.engine().config().smart_single_press);
        let loaded = storage::load_config(&dir.config_path());
        assert!(loaded.config.smart_single_press);

        // モック・自己チェック経路のアダプタは共有ゲートを公開しないため、
        // 自動抑止が有効でも WH_KEYBOARD_LL フックは一切設置されない。
        assert!(worker.volume_gate.is_none());
        assert!(!worker.volume_hook_active());

        // 古い config.json に suppress_dji_volume_up: false が残っていても、
        // 再読み込みで自動抑止（true）へ強制される。
        let legacy = AppConfig {
            smart_single_press: true,
            suppress_dji_volume_up: false,
            ..AppConfig::default()
        };
        storage::save_config(&dir.config_path(), &legacy).expect("save legacy config");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.engine().config().suppress_dji_volume_up);
        assert!(!worker.volume_hook_active());
    }

    #[test]
    fn reload_config_applies_smart_single_press_and_forces_automatic_volume_suppression() {
        let dir = TempDir::new("c4-reload");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        let config = AppConfig {
            smart_single_press: false,
            suppress_dji_volume_up: false,
            ..AppConfig::default()
        };
        storage::save_config(&dir.config_path(), &config).expect("save config");

        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(!worker.snapshot().settings.smart_single_press);
        assert!(!worker.engine().config().smart_single_press);
        assert!(worker.engine().config().suppress_dji_volume_up);
        assert!(!worker.volume_hook_active());
    }

    #[test]
    fn launch_shortcut_shields_weak_stop_only_and_unknown_frames_with_zero_purple_and_zero_idle_reads(
    ) {
        use smb_core::status::BridgeVisualState;
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;

        let dir = TempDir::new("launch-shield-clean");
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        ui.enable_light_signal();

        let ui_for_send = ui.clone();
        let (sender, sent) = MockSender::with_on_send(move || {
            // 1. launch_and_start confirms Listening via "Cancel voice connection"
            // 2. collect_intents_at immediate re-read sees weak ComposerStop (Inactive)
            // 3. +1000ms finite re-read (same LightSignal!) sees non-UIPI Unknown ("Starting voice…", Inactive)
            // 4. +2000ms finite re-read settles to real Listening (Active)
            ui_for_send.push_scripted(vec![
                fixtures::composer_voice("Cancel voice connection", CaptureState::Inactive),
                fixtures::composer_work_starting(),
                fixtures::composer_voice("Starting voice…", CaptureState::Inactive),
                fixtures::listening(),
            ]);
        });

        let config = AppConfig {
            skydive_launch_shortcut: Some("Ctrl+Shift+Space".to_string()),
            ..AppConfig::default()
        };
        let mut worker = worker_with(ui.clone(), sender, config, dir.config_path());
        listening_setup(&mut worker);

        let mut now = 100_000u64;
        for _ in 0..10 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }
        assert_eq!(worker.observed_skydive().state, SkydiveState::NotRunning);

        let shared: SharedSnapshot = Arc::new(Mutex::new(worker.snapshot()));
        let mut publisher = SnapshotPublisher::default();
        let mut shown: Vec<BridgeVisualState> = Vec::new();
        publisher.publish_if_changed(&worker, &shared, &None);

        // Press lower button once from NotRunning.
        worker
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::Button(lower_short("rx-1", TxSlot::Tx1, now)));
        now += WORKER_TICK_INTERVAL_MS;
        worker.tick_at(now);
        if publisher.publish_if_changed(&worker, &shared, &None) {
            shown.push(shared.lock().unwrap().status.state);
        }

        // Raw observation saw the weak stop-only TaskRunning, yet published display is Listening.
        assert_eq!(worker.observed_skydive().state, SkydiveState::TaskRunning);
        assert!(worker.observed_skydive().is_stop_only_task());
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Listening);
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(ui.calls().is_empty());

        let mut saw_raw_unknown = false;
        let mut settled_at = None;
        for _ in 0..20 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
            if publisher.publish_if_changed(&worker, &shared, &None) {
                shown.push(shared.lock().unwrap().status.state);
            }
            if worker.observed_skydive().state == SkydiveState::Unknown {
                saw_raw_unknown = true;
            }
            if settled_at.is_none() && worker.observed_skydive().state == SkydiveState::Listening {
                settled_at = Some(now);
            }
        }
        assert!(
            saw_raw_unknown,
            "must have observed intermediate raw Unknown"
        );
        assert!(settled_at.is_some(), "must settle to Listening");

        // Zero purple, zero orange, zero warnings across ALL published frames.
        assert!(
            !shown.contains(&BridgeVisualState::TaskRunning),
            "published frames must never flash TaskRunning: {shown:?}"
        );
        assert!(
            !shown.contains(&BridgeVisualState::NeedsAttention),
            "published frames must never flash NeedsAttention: {shown:?}"
        );
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Listening);
        assert!(
            !worker
                .snapshot()
                .log
                .iter()
                .any(|entry| entry.level == crate::model::LogLevel::Warning),
            "no warning logs should be emitted"
        );

        // After settling (including crossing the 2.5s launch hold deadline),
        // zero additional UIA reads happen while LightSignal stays unchanged.
        // Wait for ObserveSchedule's confirm read from the Active capture change first.
        for _ in 0..10 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }
        let reads_after_settle = worker.skydive_reads();
        for _ in 0..50 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }
        assert_eq!(
            worker.skydive_reads(),
            reads_after_settle,
            "zero UIA reads after launch stabilizes"
        );
    }

    #[test]
    fn launch_shortcut_via_idle_invokes_mic_once_and_shields_post_launch_stop_only_frame() {
        use smb_core::status::BridgeVisualState;
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;

        let dir = TempDir::new("launch-via-idle");
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        ui.enable_light_signal();

        let ui_for_send = ui.clone();
        let (sender, sent) = MockSender::with_on_send(move || {
            // 1. launch_and_start observes IdleNotListening -> calls invoke_start (Mic x1)
            // 2. invoke_start observes Listening ("Cancel voice connection")
            // 3. collect_intents_at re-read hits weak ComposerStop (Inactive)
            // 4. +1000ms finite re-read settles to Listening (Active)
            ui_for_send.push_scripted(vec![
                fixtures::idle(),
                fixtures::composer_voice("Cancel voice connection", CaptureState::Inactive),
                fixtures::composer_work_starting(),
                fixtures::listening(),
            ]);
        });

        let config = AppConfig {
            skydive_launch_shortcut: Some("Ctrl+Shift+Space".to_string()),
            ..AppConfig::default()
        };
        let target = SkydiveController::new(ui.clone(), sender, ExecutionMode::Live)
            .with_settle_policy(
                smb_skydive::SettlePolicy::new(
                    Duration::from_millis(10),
                    Duration::from_millis(40),
                )
                .with_sleeper(|_| {}),
            );
        let mut worker = RuntimeWorker::new(
            MockReceiverAdapter::new(),
            target,
            FixedProbe::unbound_bulk(),
            Box::new(InMemoryAutoStart::default()),
            WorkerOptions {
                config,
                config_path: dir.config_path(),
                autostart_enabled: false,
                dry_run: false,
                diagnostic_mode: DiagnosticMode::Normal,
                startup_notice: None,
            },
        );
        listening_setup(&mut worker);

        let mut now = 100_000u64;
        for _ in 0..5 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }

        let shared: SharedSnapshot = Arc::new(Mutex::new(worker.snapshot()));
        let mut publisher = SnapshotPublisher::default();
        let mut shown: Vec<BridgeVisualState> = Vec::new();
        publisher.publish_if_changed(&worker, &shared, &None);

        worker
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::Button(lower_short("rx-1", TxSlot::Tx1, now)));
        for _ in 0..15 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
            if publisher.publish_if_changed(&worker, &shared, &None) {
                shown.push(shared.lock().unwrap().status.state);
            }
        }

        assert_eq!(sent.lock().unwrap().len(), 1);
        assert_eq!(ui.calls(), vec!["start"]);
        assert!(
            !shown.contains(&BridgeVisualState::TaskRunning),
            "{shown:?}"
        );
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Listening);
    }

    #[test]
    fn launch_display_hold_clears_immediately_on_explicit_running_task_and_on_next_press() {
        use smb_core::status::BridgeVisualState;
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;

        // A: explicit running task (OtherTask) clears hold immediately.
        let dir_a = TempDir::new("launch-hold-explicit-task");
        let ui_a = MockUi::idle();
        ui_a.set_state(UiState::NotRunning);
        ui_a.enable_light_signal();
        let ui_for_send = ui_a.clone();
        let (sender_a, _) = MockSender::with_on_send(move || {
            ui_for_send.push_scripted(vec![
                fixtures::composer_voice("Cancel voice connection", CaptureState::Inactive),
                fixtures::composer_work_starting(),
                fixtures::task_running_without_title("secret task"),
            ]);
        });
        let config = AppConfig {
            skydive_launch_shortcut: Some("Ctrl+Shift+Space".to_string()),
            ..AppConfig::default()
        };
        let mut worker_a = worker_with(ui_a.clone(), sender_a, config.clone(), dir_a.config_path());
        listening_setup(&mut worker_a);
        let mut now = 100_000u64;
        worker_a
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::Button(lower_short("rx-1", TxSlot::Tx1, now)));
        now += WORKER_TICK_INTERVAL_MS;
        worker_a.tick_at(now);
        assert_eq!(
            worker_a.snapshot().status.state,
            BridgeVisualState::Listening
        );
        // At +1000ms finite re-read observes explicit TaskRunning -> immediately purple.
        for _ in 0..6 {
            now += WORKER_TICK_INTERVAL_MS;
            worker_a.tick_at(now);
        }
        assert_eq!(
            worker_a.snapshot().status.state,
            BridgeVisualState::TaskRunning
        );

        // B: next button press during hold operates on raw weak ComposerStop and clears hold.
        let dir_b = TempDir::new("launch-hold-next-press");
        let ui_b = MockUi::idle();
        ui_b.set_state(UiState::NotRunning);
        ui_b.enable_light_signal();
        let ui_for_send_b = ui_b.clone();
        let (sender_b, _) = MockSender::with_on_send(move || {
            ui_for_send_b.push_scripted(vec![
                fixtures::composer_voice("Cancel voice connection", CaptureState::Inactive),
                fixtures::composer_work_starting(),
            ]);
        });
        let mut worker_b = worker_with(ui_b.clone(), sender_b, config, dir_b.config_path());
        listening_setup(&mut worker_b);
        let mut now_b = 100_000u64;
        worker_b
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::Button(lower_short(
                "rx-1",
                TxSlot::Tx1,
                now_b,
            )));
        now_b += WORKER_TICK_INTERVAL_MS;
        worker_b.tick_at(now_b);
        // Display is shielded as Listening, while raw state is weak ComposerStop.
        assert_eq!(
            worker_b.snapshot().status.state,
            BridgeVisualState::Listening
        );
        assert!(worker_b.observed_skydive().is_stop_only_task());

        // Second lower press during hold stops the composer via live raw observation.
        now_b += 400;
        worker_b
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::Button(lower_short(
                "rx-1",
                TxSlot::Tx1,
                now_b,
            )));
        worker_b.tick_at(now_b);
        assert!(
            ui_b.calls().contains(&"stop_composer"),
            "next press must still invoke stop_composer on raw state: {:?}",
            ui_b.calls()
        );
        assert_eq!(worker_b.snapshot().status.state, BridgeVisualState::Ready);
    }

    #[test]
    fn launch_display_hold_expires_with_final_reread_and_never_copies_weak_task_to_held_display() {
        use smb_core::status::BridgeVisualState;
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;

        // Case 1: weak stop-only TaskRunning persists past deadline with unchanged LightSignal.
        let dir = TempDir::new("launch-hold-expire");
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        ui.enable_light_signal();
        let ui_for_send = ui.clone();
        let (sender, _) = MockSender::with_on_send(move || {
            ui_for_send.push_scripted(vec![
                fixtures::composer_voice("Cancel voice connection", CaptureState::Inactive),
                fixtures::composer_work_starting(),
            ]);
        });
        let config = AppConfig {
            skydive_launch_shortcut: Some("Ctrl+Shift+Space".to_string()),
            ..AppConfig::default()
        };
        let mut worker = worker_with(ui.clone(), sender, config.clone(), dir.config_path());
        listening_setup(&mut worker);

        let mut now = 100_000u64;
        worker
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::Button(lower_short("rx-1", TxSlot::Tx1, now)));
        now += WORKER_TICK_INTERVAL_MS;
        worker.tick_at(now);
        let hold_start = now;
        assert_eq!(worker.snapshot().status.state, BridgeVisualState::Listening);

        // Before deadline: stays shielded as Listening.
        while now + WORKER_TICK_INTERVAL_MS < hold_start + TRANSITION_GRACE_MS {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
            assert_eq!(
                worker.snapshot().status.state,
                BridgeVisualState::Listening,
                "at +{}ms",
                now - hold_start
            );
        }
        let reads_before_deadline = worker.skydive_reads();
        // Cross deadline: guaranteed final re-read runs once, then reveals real TaskRunning.
        now += WORKER_TICK_INTERVAL_MS;
        worker.tick_at(now);
        assert!(
            worker.skydive_reads() > reads_before_deadline,
            "deadline must trigger guaranteed final re-read even with unchanged LightSignal"
        );
        assert_eq!(
            worker.snapshot().status.state,
            BridgeVisualState::TaskRunning
        );

        // After expiry, zero further UIA reads while LightSignal stays unchanged.
        let reads_after_deadline = worker.skydive_reads();
        for _ in 0..30 {
            now += WORKER_TICK_INTERVAL_MS;
            worker.tick_at(now);
        }
        assert_eq!(worker.skydive_reads(), reads_after_deadline);

        // Case 2: if the deadline final re-read sees non-UIPI Unknown after a weak
        // stop-only TaskRunning, the weak TaskRunning must NOT be copied into held_display.
        let dir2 = TempDir::new("launch-hold-no-copy-weak");
        let ui2 = MockUi::idle();
        ui2.set_state(UiState::NotRunning);
        ui2.enable_light_signal();
        let ui2_send = ui2.clone();
        let (sender2, _) = MockSender::with_on_send(move || {
            ui2_send.push_scripted(vec![
                fixtures::composer_voice("Cancel voice connection", CaptureState::Inactive),
                fixtures::composer_work_starting(),
            ]);
        });
        let mut worker2 = worker_with(ui2.clone(), sender2, config, dir2.config_path());
        listening_setup(&mut worker2);

        let mut now2 = 100_000u64;
        worker2
            .engine_mut()
            .adapter_mut()
            .push_event(AdapterEvent::Button(lower_short("rx-1", TxSlot::Tx1, now2)));
        now2 += WORKER_TICK_INTERVAL_MS;
        worker2.tick_at(now2);
        let hold_start2 = now2;
        while now2 + WORKER_TICK_INTERVAL_MS < hold_start2 + TRANSITION_GRACE_MS {
            now2 += WORKER_TICK_INTERVAL_MS;
            worker2.tick_at(now2);
        }
        // Switch underlying screen to non-UIPI Unknown (same LightSignal!) right at deadline.
        ui2.set_custom(Some(fixtures::composer_voice(
            "Starting voice…",
            CaptureState::Inactive,
        )));
        now2 += WORKER_TICK_INTERVAL_MS;
        worker2.tick_at(now2);
        assert_eq!(worker2.observed_skydive().state, SkydiveState::Unknown);
        assert_eq!(
            worker2.snapshot().status.state,
            BridgeVisualState::NeedsAttention,
            "weak stop-only TaskRunning must never be copied into held_display"
        );
    }
}
