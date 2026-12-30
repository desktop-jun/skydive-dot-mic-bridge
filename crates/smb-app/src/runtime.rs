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
//!   聞き取りだけを停止試行する。「下ボタンで操作する」を OFF にしたときも同じ。
//! - 操作の ON/OFF は「下ボタンで操作する」の 1 つだけ。エンジンのマスター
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
use smb_core::config::{AppConfig, ButtonTarget, SelectorSettings};
use smb_core::identity::{TxId, TxSlot};
use smb_core::mode::TxMode;
use smb_core::parse_device_id;
use smb_core::status::{NoActionReason, PressFeedback};
use smb_core::target::{ActionTarget, GuardEvent, GuardTrigger, SkydiveState, TargetResult};
use smb_core::volume_suppression::{VolumeSuppressionGate, VolumeSuppressionStats};
use smb_core::{tr, trf};
use smb_dji::adapter::ReceiverAdapter;
use smb_dji::duml::ReceiverModel;
use smb_dji::engine::{ActionOutcome, BridgeEngine, EngineEvent};
use smb_skydive::{
    ExecutionMode, HelperEnableOutcome, HelperStatus, IntentRecord, LightSignal, ShortcutSender,
    ShortcutSpec, SkydiveController, SkydiveUiBackend, StateReport, WarmUp, WarmUpSkip,
};

use crate::autostart::AutoStartBackend;
use crate::dots::{
    AbortResult, DotsSession, DotsUi, FinishResult, NoDotsUi, StartStep, BUTTON_DESTINATION,
};
use crate::model::{
    build_snapshot, default_tx_name, ActionResultView, ControlFacts, DashboardSnapshot,
    DetectionMethod, DetectionMethodStatus, DetectionState, DetectionStatusView, DiagnosticMode,
    GuardWarningView, HomeStatus, LogEntry, LogRing, ReceiverFacts, RxManualBindingFacts,
    SkydiveHelperView, SnapshotFacts,
};
use crate::selector::{Effect, Notice, PressContext, Selector, SelectorPhase};
use crate::storage;
#[cfg(windows)]
use crate::volume_hook::VolumeUpHook;

/// ワーカーの周回間隔（ms）。
pub const WORKER_TICK_INTERVAL_MS: u64 = 200;
const HOME_STATUS_INTERVAL_MS: u64 = 1_000;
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
pub trait RuntimeTarget: ActionTarget<State = SkydiveState> {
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
        HelperEnableOutcome::Failed(
            tr!(
                "この構成では Skydive 操作ヘルパーを利用できません",
                "The Skydive control helper isn't available in this setup"
            )
            .to_string(),
        )
    }
    /// Skydive 操作ヘルパーを切断する（Shutdown 送信＋切断）。
    fn disable_helper(&mut self) {}
    /// Skydive のプロセスへ問い合わせずに読める軽量信号。
    ///
    /// `None`（既定）は「軽量信号を持たない」。その場合は従来どおり状態を定期的に読む。
    fn light_signal(&self) -> Option<LightSignal> {
        None
    }
    /// `Skydive.exe` のプロセスが 1 つも無いときだけ、押下を待たずに Skydive の
    /// アプリを起動して画面が出るのを待つ（聞き取りは始めない）。
    ///
    /// アプリを起動できないターゲットは何もしない（既定）。
    fn warm_up_if_absent(&mut self) -> WarmUp {
        WarmUp::Skipped(WarmUpSkip::NoLauncher)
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

impl<U, S, L> RuntimeTarget for SkydiveController<U, S, L>
where
    U: SkydiveUiBackend + HelperControl,
    S: ShortcutSender,
    L: smb_skydive::SkydiveAppLauncher,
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

    fn warm_up_if_absent(&mut self) -> WarmUp {
        SkydiveController::warm_up_if_absent(self)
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

    /// Check Windows capture-endpoint metadata without opening an audio stream.
    fn dji_capture_present(&self) -> Option<bool> {
        None
    }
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
                detail: tr!(
                    "DJI HID コレクションを検出しません（読み取り専用確認）",
                    "No DJI HID collection found (read-only check)"
                )
                .to_string(),
            },
            Ok(collections) => DetectionMethodStatus {
                method: DetectionMethod::Hid,
                state: DetectionState::Ready,
                detail: trf!(
                    "DJI HID コレクション {} 件を検出（読み取り専用確認。ボタン動作の確認は別途）",
                    "DJI HID collections found: {} (read-only check; button behavior is checked separately)",
                    collections.len()
                ),
            },
            Err(err) => DetectionMethodStatus {
                method: DetectionMethod::Hid,
                state: DetectionState::Error,
                detail: trf!("HID 列挙に失敗: {err}", "HID enumeration failed: {err}"),
            },
        };

        let (bulk, target_present) = match probe_bulk_access() {
            BulkAccessStatus::Ready(interface) => (
                DetectionMethodStatus {
                    method: DetectionMethod::WinUsbPassiveBulk,
                    state: DetectionState::Ready,
                    detail: trf!(
                        "{} は WinUSB にバインド済み（パッシブ監視が可能）: {}",
                        "{} is bound to WinUSB (passive monitoring is available): {}",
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
                    detail: trf!(
                        "MI_{:02} は WinUSB 未バインド（{} / {}）。ドライバーは変更しません",
                        "MI_{:02} is not bound to WinUSB ({} / {}). The driver is left unchanged",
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
                    detail: tr!(
                        "対象の DJI RX (2CA3:4015/4115/4011) を検出しません",
                        "No supported DJI receiver (2CA3:4015/4115/4011) found"
                    )
                    .to_string(),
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

    fn dji_capture_present(&self) -> Option<bool> {
        smb_diag::audio::dji_capture_present()
    }
}

// ---------------------------------------------------------------------------
// コマンド
// ---------------------------------------------------------------------------

/// One change to the look or place of the on-screen prompt. Each is applied
/// to what is stored at that moment, so that two changes made in quick
/// succession (a drag and a colour) never undo each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayChange {
    /// How the prompt is drawn.
    Style(smb_core::config::OverlayStyle),
    /// Where it was dragged to.
    Place {
        /// Horizontal place, 0–10,000.
        x: u16,
        /// Vertical place, 0–10,000.
        y: u16,
    },
    /// The size the wheel gave it, in percent.
    Scale(u16),
    /// Back to the bottom centre of the screen, at the normal size.
    ResetPlace,
    /// The main colour of one side.
    Color(crate::selector::Choice, smb_core::config::Rgb),
    /// Both main colours back to the ones the application ships with.
    ResetColors,
}

impl OverlayChange {
    /// `overlay` with this change made.
    pub fn apply(
        self,
        mut overlay: smb_core::config::OverlaySettings,
    ) -> smb_core::config::OverlaySettings {
        use crate::selector::Choice;
        let default = smb_core::config::OverlaySettings::default();
        match self {
            Self::Style(style) => overlay.style = style,
            Self::Place { x, y } => (overlay.x, overlay.y) = (x, y),
            Self::Scale(scale_pct) => overlay.scale_pct = scale_pct,
            Self::ResetPlace => {
                (overlay.x, overlay.y) = (default.x, default.y);
                overlay.scale_pct = default.scale_pct;
            }
            Self::Color(Choice::Skydive, color) => overlay.skydive_color = color,
            Self::Color(Choice::Dots, color) => overlay.dots_color = color,
            Self::ResetColors => {
                overlay.skydive_color = default.skydive_color;
                overlay.dots_color = default.dots_color;
            }
        }
        overlay.normalize();
        overlay
    }
}

/// UI からワーカーへ送るコマンド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeCommand {
    /// 受信機アダプタがイベントを積んだので、次の周期を待たずに取り込む。
    Wake,
    /// Dry-Run モードを設定する。
    SetDryRun(bool),
    /// Dry-Run モードを反転する。
    ToggleDryRun,
    /// Save validated selector and Dot preferences.
    SetSelectorSettings(SelectorSettings),
    /// Display one silent cycle of the native picker.
    PreviewSelector,
    /// Change one thing about the look or place of the on-screen prompt.
    UpdateOverlay(OverlayChange),
    /// Save the display language preference. The window applies it.
    SetLanguage(smb_core::i18n::LanguageSetting),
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
    /// 接続中の受信機（1 台）の「下ボタンで操作する」を ON/OFF する。許可の手順は
    /// 無く、受信機は最初から ON。OFF にしたことだけが設定に残る。
    SetReceiverButtonControl(bool),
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
    /// Enable the independent picker and Dot.
    pub enable_selector: bool,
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
            enable_selector: false,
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
/// `%LOCALAPPDATA%\SkydiveDotMicBridge\diagnostics\smb-app-diagnostics-<秒>.json` へ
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
    storage::atomic_write(&path, json.as_bytes()).map_err(|err| {
        trf!(
            "診断レポートの書き込みに失敗しました: {err}",
            "Couldn't write the diagnostic report: {err}"
        )
    })?;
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
    /// ダッシュボードを前面へ戻す合図の回数（UI が増加を見て 1 回だけ戻す）。
    refocus_seq: u64,
    /// 「Skydive に接続…」が成功した直後で、Skydive の事前起動をまだ試していない。
    warm_up_pending: bool,
    press_seq: u64,
    press_tx: Option<TxId>,
    home_status: HomeStatus,
    next_home_update_ms: u64,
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
    selector: Option<SelectorRuntime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PressScope {
    rx: String,
    tx: TxId,
}

struct SelectorRuntime {
    machine: Selector,
    owner: Option<PressScope>,
    queued_start: Option<PressScope>,
    dots: Option<DotsSession>,
    ui: Box<dyn DotsUi>,
}

impl SelectorRuntime {
    fn new(ui: Box<dyn DotsUi>) -> Self {
        Self {
            machine: Selector::default(),
            owner: None,
            queued_start: None,
            dots: None,
            ui,
        }
    }
}

/// What to tell the user after a press that did not start or stop anything.
fn selection_feedback(phase: SelectorPhase) -> Option<PressFeedback> {
    match phase {
        SelectorPhase::Selecting { preview: false, .. } => Some(PressFeedback::done(tr!(
            "下ボタンでもう一度押して選択",
            "Press again to choose"
        ))),
        SelectorPhase::Notice { notice, .. } => Some(match notice {
            Notice::MicBusy
            | Notice::DotsUnavailable
            | Notice::SkydiveBusy
            | Notice::DotNotOpened
            | Notice::DotsNotSent => PressFeedback::warning(notice_text(notice)),
            _ => PressFeedback::done(notice_text(notice)),
        }),
        _ => None,
    }
}

/// One-line wording of a selector notice (feedback line and log).
pub(crate) fn notice_text(notice: Notice) -> &'static str {
    match notice {
        Notice::Cancelled => tr!(
            "取り消しました（何も開始していません）",
            "Canceled. Nothing was started"
        ),
        Notice::DotsDiscarded => tr!(
            "Dot を取り消しました（送信していません）",
            "Dot canceled. Nothing was sent"
        ),
        Notice::DotsStoppedTextKept => tr!(
            "Dot を止めました（送信していません）。入力欄に文字が残っている場合があります",
            "Dot stopped. Nothing was sent, but text may remain in the message box"
        ),
        Notice::MicBusy => tr!(
            "Skydive がマイクを使用中のため、開始しませんでした。Skydive の画面を確認してください",
            "Nothing was started because Skydive is using the microphone. Check the Skydive window"
        ),
        Notice::DotsUnavailable => tr!(
            "Dot を開始できませんでした。ChatGPT アプリを開いてください",
            "Couldn't start Dot. Open the ChatGPT app first"
        ),
        Notice::DotsEnded => tr!(
            "Dot の音声入力は ChatGPT 側で終了済みでした（この押下では何も操作していません）",
            "Dot dictation had already ended in ChatGPT. This press did nothing"
        ),
        Notice::SkydiveBusy => tr!(
            "Skydive の切り替わり中だったため、開始しませんでした。もう一度押してください",
            "Skydive was switching states, so nothing was started. Press again"
        ),
        Notice::DotNotOpened => tr!(
            "Dot を開けませんでした（音声入力は開始していません）。ChatGPT で Dot を開いてから、もう一度押してください",
            "Couldn't open Dot, so dictation wasn't started. Open Dot in ChatGPT, then press again"
        ),
        Notice::DotsNotSent => tr!(
            "Dot が表示されていないため、送信しませんでした。ChatGPT の画面を確認してください",
            "Dot was no longer on screen, so nothing was sent. Check the ChatGPT window"
        ),
    }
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
        // 操作の ON/OFF は「下ボタンで操作する」だけ。古い設定ファイルに
        // `master_enabled: false` が残っていても、操作できない状態に閉じ込めない。
        // 帰属を確認できない押下は、これとは無関係に何も操作しない（fail-closed）。
        let mut options = options;
        options.config.master_enabled = true;
        let enable_selector = options.enable_selector;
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
            refocus_seq: 0,
            warm_up_pending: false,
            press_seq: 0,
            press_tx: None,
            home_status: HomeStatus::default(),
            next_home_update_ms: 0,
            skydive_report: StateReport::unreadable(tr!(
                "まだ観測していません",
                "Not observed yet"
            )),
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
            selector: None,
        };
        if enable_selector {
            let mut ui: Box<dyn DotsUi> = Box::new(NoDotsUi);
            #[cfg(windows)]
            if !worker.dry_run {
                ui = Box::new(crate::dots::WindowsDotsUi);
            }
            worker.enable_selector(ui);
        }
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
            tr!(
                "起動: 読み取り専用プローブを実行します（ドライバーは変更しません。オーディオ設定・既定マイクも変更しません）",
                "Startup: running read-only probes (drivers, audio settings and the default microphone are left unchanged)"
            ),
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
        worker.refresh_detection(false, tr!("起動時プローブ", "Startup probe"));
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
        snapshot.refocus_seq = self.refocus_seq;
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
            refocus_seq: self.refocus_seq,
            press_seq: self.press_seq,
            press_tx: self.press_tx.clone(),
            // The text itself is part of what is shown: publish again when
            // the window has switched the language.
            language: smb_core::i18n::language(),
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
            home: self.home_status,
            selector: self
                .selector
                .as_ref()
                .map(|selector| crate::model::SelectorView {
                    phase: selector.machine.phase(),
                    epoch: Some(self.started),
                })
                .unwrap_or_default(),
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

    /// 「Skydive に接続…」が成功した直後に 1 回だけ、Skydive の事前起動を試す。
    /// 何かを行って表示が変わったら `true`。
    ///
    /// Live モードで、接続が続いていて、`Skydive.exe` のプロセスが 1 つも無いとき
    /// だけ、公式のアプリ起動で立ち上げて画面が出るのを待つ（最初の押下で起動を
    /// 待たずに済むようにする）。Mic は押さず、起動ショートカットも送らないので、
    /// 聞き取りは始まらない。すでにプロセスがあれば何もしない。起動できなくても
    /// 接続はそのままで、ログに残すだけにする。
    ///
    /// 起動を待つ間はワーカーが止まるので、接続の結果を公開した後に呼ぶ。
    pub fn run_pending_warm_up(&mut self) -> bool {
        if !std::mem::take(&mut self.warm_up_pending) {
            return false;
        }
        // 下ボタンが Dot だけを操作する設定では、このアプリは Skydive を使わない。
        if self.engine.config().selector.target == ButtonTarget::Dots {
            return false;
        }
        let target = self.engine.target();
        if target.execution_mode() != ExecutionMode::Live
            || !matches!(target.helper_status(), HelperStatus::Connected { .. })
        {
            return false;
        }
        let outcome = self.engine.target_mut().warm_up_if_absent();
        let ready = outcome.is_ready();
        match outcome {
            WarmUp::Skipped(_) => return false,
            WarmUp::Failed { app_id, error } => {
                self.push_log(
                    true,
                    trf!(
                        "Skydive が起動していませんでしたが、あらかじめ起動しておくことはできませんでした（{error} / アプリ起動: {app_id}）。Skydive 操作ヘルパーへの接続はそのままです。",
                        "Skydive wasn't running and couldn't be opened ahead of time ({error} / app launch: {app_id}). The Skydive control helper stays connected."
                    ),
                );
            }
            WarmUp::Opened { app_id, after } => {
                if ready {
                    self.push_log(
                        false,
                        trf!(
                            "Skydive が起動していなかったため、あらかじめ起動しました（聞き取りは開始していません / アプリ起動: {app_id}）。",
                            "Skydive wasn't running, so it was opened ahead of time. Listening was not started. (App launch: {app_id})"
                        ),
                    );
                    // 起動した Skydive が前面に出るので、表示中のダッシュボードを戻す。
                    self.refocus_seq += 1;
                } else {
                    self.push_log(
                        true,
                        trf!(
                            "Skydive をあらかじめ起動しようとしましたが、まだ画面を確認できていません（聞き取りは開始していません / アプリ起動: {app_id}）。",
                            "Skydive was opened ahead of time, but its window hasn't been seen yet. Listening was not started. (App launch: {app_id})"
                        ),
                    );
                }
                let now = self.now_ms();
                self.apply_skydive_report_at(after, now);
            }
        }
        true
    }

    /// 「いま下ボタンを押したらどうなるか」の材料をエンジンから読み取る。
    fn control_facts(&self) -> ControlFacts {
        ControlFacts {
            readiness: self.engine.press_readiness(),
            stop_unconfirmed: self.engine.stop_unconfirmed(),
            last_feedback: self.last_feedback.clone(),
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
                tr!(
                    "デバイス構成の変化を検知しました。Listen-Guard に安全通知します（アプリ所有の聞き取りのみ停止試行）",
                    "Device change detected. Sending a safety notification to Listen-Guard (it only tries to stop listening that this app started)"
                ),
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

    fn enable_selector(&mut self, ui: Box<dyn DotsUi>) {
        self.engine.enable_selector();
        self.selector = Some(SelectorRuntime::new(ui));
    }

    fn cancel_selector(&mut self) {
        let Some(selector) = &mut self.selector else {
            return;
        };
        let stop = selector.machine.cancel() == Some(Effect::StopDots);
        selector.queued_start = None;
        selector.owner = None;
        let session = selector.dots.take();
        if stop {
            if let Some(session) = session {
                match session.stop(selector.ui.as_mut()) {
                    Ok(()) => self.push_log(
                        false,
                        tr!(
                            "Dot を終了しました（送信なし）",
                            "Dot stopped (nothing sent)"
                        ),
                    ),
                    Err(error) => {
                        self.dots_error(tr!("Dot を終了できません", "Couldn't stop Dot"), error)
                    }
                }
            }
        }
    }

    fn dots_error(&mut self, message: &str, error: String) {
        let detail = trf!("{message}。{error}", "{message}. {error}");
        self.last_feedback = Some(PressFeedback::warning(&detail));
        self.push_log(true, detail);
    }

    /// What is known at the moment of a press, from one fresh read of Skydive
    /// and one read-only check of the Dot window.
    fn press_context(&self) -> PressContext {
        // One read of the Skydive screen, taken through `state()` so that the
        // target remembers it: a press handed to Skydive (`selector_skydive`)
        // decides between the composer's Stop and the ordinary one from that
        // remembered observation, exactly as a press without the picker does.
        let target = self.engine.target();
        let state = target.state();
        let report = target
            .last_observation()
            .filter(|report| report.state == state)
            .unwrap_or_else(|| target.observe_report());
        let ui = self.selector.as_ref().map(|selector| &selector.ui);
        PressContext {
            skydive: report.state,
            smart: self.engine.config().smart_single_press,
            dots_startable: ui.is_some_and(|ui| ui.window_present() != Some(false)),
            mic_busy: report.detail.wasapi_capture_active == Some(true),
            // The pill is there, so Skydive is doing something, but this
            // read could not say what. Not when Windows hides the screen
            // (UIPI): that lasts, and Dot must stay reachable then.
            skydive_busy: report.state == SkydiveState::Unknown
                && report.detail.has_task_window
                && !report.detail.uipi_blocked,
        }
    }

    fn selector_pressed(&mut self, scope: PressScope) {
        if !self.engine.selector_can_act(&scope.rx, &scope.tx) {
            return;
        }
        if self.selector.is_none() {
            return;
        }
        let target = self.engine.config().selector.target;
        if target == ButtonTarget::Skydive {
            // Skydive only: no picker, no Dot, and nothing on screen. Every
            // press is the ordinary Skydive single press; the engine does
            // the one read of Skydive itself and decides. (Nothing of the
            // selector is in progress in this mode: switching to it ends
            // it. Clearing it here costs nothing and keeps that true.)
            self.cancel_selector();
            let now = self.now_ms().max(self.display_clock_ms);
            self.press_seq += 1;
            self.press_tx = Some(scope.tx.clone());
            if let Some(event) = self.engine.selector_single_press(&scope.rx, &scope.tx, now) {
                self.process_selector_result(event);
            }
            return;
        }
        let Some(selector) = &self.selector else {
            return;
        };
        let mut resting = selector.machine.phase().is_resting();
        if selector.queued_start.is_some() || (!resting && selector.owner.as_ref() != Some(&scope))
        {
            return;
        }
        // A Dot session that was ended inside ChatGPT (sent by hand, or
        // stopped there) must not take this press away from Skydive. Close
        // it without operating anything; the press is then judged below as a
        // press at rest.
        let mut dots_ended = false;
        if matches!(
            selector.machine.phase(),
            SelectorPhase::DotsListening { .. }
        ) {
            let selector = self.selector.as_mut().expect("selector is enabled");
            let ended = match &selector.dots {
                Some(session) => session.ended_elsewhere(selector.ui.as_mut()),
                None => false,
            };
            if ended {
                selector.dots = None;
                let _ = selector.machine.cancel();
                selector.owner = None;
                dots_ended = true;
                resting = true;
                self.push_log(
                    false,
                    tr!(
                        "Dot の音声入力は ChatGPT 側で終了済みでした",
                        "Dot dictation had already ended in ChatGPT"
                    ),
                );
            }
        }
        let context = if resting {
            self.press_context()
        } else {
            // No Skydive UI reads here while choosing or while Dot is active.
            PressContext::ready(
                SkydiveState::Unknown,
                self.engine.config().smart_single_press,
            )
        };
        let now = self.now_ms().max(self.display_clock_ms);
        let settings = &self.engine.config().selector;
        let selector = self.selector.as_mut().expect("selector is enabled");
        if dots_ended {
            // The one thing this press may still do is what it always does
            // first when nothing is in progress: stop Skydive. It never
            // starts anything, because the user pressed to end a dictation.
            let stops_skydive = target != ButtonTarget::Dots
                && (context.skydive == SkydiveState::Listening
                    || (context.skydive == SkydiveState::TaskRunning && context.smart));
            if !stops_skydive {
                selector.machine.dots_cancelled(now, Notice::DotsEnded);
                self.press_seq += 1;
                self.press_tx = Some(scope.tx.clone());
                self.last_feedback = selection_feedback(selector.machine.phase());
                return;
            }
        }
        if resting {
            selector.owner = Some(scope.clone());
        }
        let effect = selector.machine.press(now, &context, settings);
        let phase = selector.machine.phase();
        self.press_seq += 1;
        self.press_tx = Some(scope.tx.clone());
        if effect.is_none() {
            self.last_feedback = selection_feedback(phase).or(self.last_feedback.take());
        }
        match effect {
            // The press is about Skydive (it listens, works, holds the
            // microphone or is between two states). It is the ordinary
            // single press, decided from the read that `press_context` has
            // just taken, so Skydive is read once, as without the picker.
            // Nothing is put on screen for it.
            Some(Effect::PressSkydive | Effect::StopSkydive) => {
                selector.owner = None;
                if let Some(event) =
                    self.engine
                        .selector_skydive(&scope.rx, &scope.tx, context.skydive, now)
                {
                    self.process_selector_result(event);
                }
            }
            Some(Effect::StartSkydive) => self.queue_skydive_start(scope),
            Some(Effect::StartDots) => self.start_dots(),
            Some(Effect::FinishDots { submit, delay_ms }) => self.finish_dots(submit, delay_ms),
            Some(Effect::StopDots) => self.finish_dots(false, 0),
            Some(Effect::AbortDots) => self.abort_dots(),
            Some(Effect::DropDots) => self.drop_dots(),
            Some(Effect::OpenDots | Effect::ConfirmDotsStart | Effect::SubmitDots) | None => (),
        }
    }

    fn queue_skydive_start(&mut self, scope: PressScope) {
        // Publish the closed overlay first. Starting Skydive can wait several
        // seconds for the voice input UI to settle. The choice is made: from
        // here on the selector has no part in it, and nothing more is shown.
        if let Some(selector) = &mut self.selector {
            selector.owner = None;
            selector.queued_start = Some(scope);
        }
        self.last_feedback = Some(PressFeedback::done(tr!(
            "Skydive を開始します",
            "Starting Skydive"
        )));
    }

    fn start_dots(&mut self) {
        let dry_run = self.dry_run;
        let Some(selector) = &mut self.selector else {
            return;
        };
        match DotsSession::begin(selector.ui.as_mut(), dry_run, BUTTON_DESTINATION) {
            Ok((session, step)) => {
                selector.dots = Some(session);
                self.dots_start_step(step);
            }
            Err(error) => {
                self.cancel_selector();
                self.dots_error(tr!("Dot を開始できません", "Couldn't start Dot"), error);
            }
        }
    }

    /// Follow one step of starting Dot: either dictation was asked for, or
    /// the dot is still being opened.
    fn dots_start_step(&mut self, step: StartStep) {
        let now = self.now_ms().max(self.display_clock_ms);
        let settings = self.engine.config().selector.clone();
        let Some(selector) = &mut self.selector else {
            return;
        };
        match step {
            StartStep::Requested => {
                selector.machine.wait_for_dots_start(now, &settings);
                self.last_feedback =
                    Some(PressFeedback::done(tr!("Dot を開始します", "Starting Dot")));
                self.confirm_dots_start();
            }
            StartStep::Opening
                if !matches!(selector.machine.phase(), SelectorPhase::DotsOpening { .. }) =>
            {
                selector.machine.wait_for_dot(now, &settings);
                let message = tr!("Dot を開いています…", "Opening Dot…");
                self.last_feedback = Some(PressFeedback::done(message));
                self.push_log(false, message);
            }
            StartStep::Opening => {
                if selector.machine.retry_dots(now) {
                    return;
                }
                // Time is up. The session is dropped first, so a dot that
                // appears from now on is never dictated to.
                let reason = selector
                    .dots
                    .take()
                    .and_then(|session| session.obstacle().map(str::to_string));
                selector.owner = None;
                selector.machine.dots_cancelled(now, Notice::DotNotOpened);
                let message = notice_text(Notice::DotNotOpened);
                self.last_feedback = Some(PressFeedback::warning(message));
                self.push_log(
                    true,
                    match reason {
                        Some(reason) => trf!("{message}（{reason}）", "{message} ({reason})"),
                        None => message.to_string(),
                    },
                );
            }
        }
    }

    /// Look whether the dot is shown yet. Dictation is started from here, and
    /// only while the selector is still waiting for the dot.
    fn poll_dot_opening(&mut self) {
        let now = self.now_ms().max(self.display_clock_ms);
        let Some(selector) = &mut self.selector else {
            return;
        };
        let SelectorPhase::DotsOpening { started_ms, .. } = selector.machine.phase() else {
            return;
        };
        let Some(session) = &mut selector.dots else {
            return;
        };
        let fallback = now.saturating_sub(started_ms) >= crate::selector::DOT_SHORTCUT_FALLBACK_MS;
        match session.advance(selector.ui.as_mut(), fallback) {
            Ok(step) => self.dots_start_step(step),
            Err(error) => {
                self.cancel_selector();
                self.dots_error(tr!("Dot を開始できません", "Couldn't start Dot"), error);
            }
        }
    }

    /// The user pressed while the dot was being opened. Nothing was dictated;
    /// the session is forgotten so that nothing is dictated later either.
    fn drop_dots(&mut self) {
        let Some(selector) = &mut self.selector else {
            return;
        };
        selector.dots = None;
        selector.owner = None;
        let message = notice_text(Notice::Cancelled);
        self.last_feedback = Some(PressFeedback::done(message));
        self.push_log(false, message);
    }

    /// Cancel Dot because the user pressed again right after it started.
    /// Nothing is ever sent from here.
    fn abort_dots(&mut self) {
        let Some(selector) = &mut self.selector else {
            return;
        };
        let result = match &selector.dots {
            Some(session) => session.abort(selector.ui.as_mut()),
            None => Ok(AbortResult::Discarded),
        };
        let now = self.now_ms().max(self.display_clock_ms);
        let selector = self.selector.as_mut().expect("selector is enabled");
        let notice = match result {
            Ok(AbortResult::Discarded) => Notice::DotsDiscarded,
            Ok(AbortResult::StoppedTextKept) => Notice::DotsStoppedTextKept,
            Ok(AbortResult::Pending) => {
                if selector.machine.retry_dots(now) {
                    return;
                }
                // Timed out without a usable control. If dictation never
                // appeared there is nothing left to cancel.
                let recording = selector
                    .dots
                    .as_ref()
                    .map(|session| session.recording(selector.ui.as_mut()));
                if matches!(recording, Some(Ok(false)) | None) {
                    Notice::Cancelled
                } else {
                    self.cancel_selector();
                    self.dots_error(
                        tr!("Dot を取り消せません", "Couldn't cancel Dot"),
                        tr!(
                            "取り消すボタンが見つかりませんでした。ChatGPT の画面で音声入力が止まっているか確認してください",
                            "No cancel control was found. Check in ChatGPT that dictation has stopped"
                        )
                        .to_string(),
                    );
                    return;
                }
            }
            Err(error) => {
                self.cancel_selector();
                self.dots_error(tr!("Dot を取り消せません", "Couldn't cancel Dot"), error);
                return;
            }
        };
        selector.dots = None;
        selector.owner = None;
        selector.machine.dots_cancelled(now, notice);
        let message = notice_text(notice);
        self.last_feedback = Some(PressFeedback::done(message));
        self.push_log(false, message);
    }

    fn confirm_dots_start(&mut self) {
        let Some(selector) = &mut self.selector else {
            return;
        };
        let Some(session) = &selector.dots else {
            return;
        };
        let started = session.recording(selector.ui.as_mut());
        let now = self.now_ms().max(self.display_clock_ms);
        let selector = self.selector.as_mut().expect("selector is enabled");
        if matches!(started, Ok(true)) {
            let settings = &self.engine.config().selector;
            selector.machine.dots_started(now, settings);
            let message = if self.dry_run {
                tr!("Dry-Run: Dot 開始", "Dry run: start Dot")
            } else {
                tr!("Dot 音声入力を確認しました", "Dot dictation started")
            };
            self.last_feedback = Some(PressFeedback::done(message));
            self.push_log(false, message);
        } else if !selector.machine.retry_dots(now) {
            self.cancel_selector();
            self.dots_error(
                tr!("Dot を開始できません", "Couldn't start Dot"),
                started.err().unwrap_or_else(|| {
                    tr!(
                        "音声入力の開始を確認できません",
                        "Couldn't confirm that dictation started"
                    )
                    .into()
                }),
            );
        }
    }

    fn finish_dots(&mut self, submit: bool, delay_ms: u16) {
        let Some(selector) = &mut self.selector else {
            return;
        };
        let Some(session) = &selector.dots else {
            return;
        };
        match session.finish(selector.ui.as_mut(), submit) {
            Ok(FinishResult::Sent) => self.complete_dots(true),
            Ok(FinishResult::Stopped) => self.complete_dots(false),
            Ok(FinishResult::LeftDot) => {
                let now = self.now_ms().max(self.display_clock_ms);
                let selector = self.selector.as_mut().expect("selector is enabled");
                selector.dots = None;
                selector.owner = None;
                selector.machine.dots_cancelled(now, Notice::DotsNotSent);
                let message = notice_text(Notice::DotsNotSent);
                self.last_feedback = Some(PressFeedback::warning(message));
                self.push_log(true, message);
            }
            Ok(FinishResult::WaitForSend) => {
                let now = self.now_ms().max(self.display_clock_ms);
                self.selector
                    .as_mut()
                    .expect("selector is enabled")
                    .machine
                    .wait_for_dots_send(now, delay_ms);
            }
            Err(error) => {
                self.cancel_selector();
                self.dots_error(tr!("Dot を終了できません", "Couldn't stop Dot"), error);
            }
        }
    }

    fn complete_dots(&mut self, submitted: bool) {
        let now = self.now_ms().max(self.display_clock_ms);
        let Some(selector) = &mut self.selector else {
            return;
        };
        selector.dots = None;
        selector.machine.dots_finished(now, submitted);
        let message = if self.dry_run {
            tr!("Dry-Run: Dot 入力の確定", "Dry run: finish Dot input")
        } else if submitted {
            tr!("Dot を送信しました", "Dot sent")
        } else {
            tr!("Dot 入力を終了しました", "Dot dictation finished")
        };
        self.last_feedback = Some(PressFeedback::done(message));
        self.push_log(false, message);
    }

    fn poll_dots_send(&mut self) {
        let Some(selector) = &mut self.selector else {
            return;
        };
        let Some(session) = &selector.dots else {
            return;
        };
        let sent = session.try_send(selector.ui.as_mut());
        let now = self.now_ms().max(self.display_clock_ms);
        match sent {
            Ok(true) => self.complete_dots(true),
            Ok(false)
                if self
                    .selector
                    .as_mut()
                    .expect("selector is enabled")
                    .machine
                    .retry_dots(now) => {}
            result => {
                self.cancel_selector();
                self.dots_error(
                    tr!("Dot を送信できません", "Couldn't send Dot"),
                    result.err().unwrap_or_else(|| {
                        tr!(
                            "送信ボタンが有効になりませんでした",
                            "The send button didn't become available"
                        )
                        .into()
                    }),
                );
            }
        }
    }

    fn tick_selector(&mut self, now: u64, run_queued_start: bool) {
        let Some(selector) = &mut self.selector else {
            return;
        };
        if selector
            .owner
            .as_ref()
            .is_some_and(|scope| !self.engine.selector_can_act(&scope.rx, &scope.tx))
        {
            self.cancel_selector();
            return;
        }
        if run_queued_start {
            if let Some(scope) = selector.queued_start.take() {
                // Skydive was chosen in the picker. What follows is the
                // ordinary Skydive single press and nothing else: Skydive is
                // read now, and from that it is launched with the launch
                // shortcut, asked to listen, stopped, or left alone with the
                // reason, exactly as a press does without the picker.
                selector.owner = None;
                if let Some(event) = self.engine.selector_single_press(&scope.rx, &scope.tx, now) {
                    self.process_selector_result(event);
                }
                return;
            }
        }
        // Time alone never starts anything: it only closes the picker and
        // moves a Dot session along.
        match selector.machine.tick(now) {
            Some(Effect::StopDots) => self.finish_dots(false, 0),
            Some(Effect::OpenDots) => self.poll_dot_opening(),
            Some(Effect::ConfirmDotsStart) => self.confirm_dots_start(),
            Some(Effect::SubmitDots) => self.poll_dots_send(),
            Some(Effect::AbortDots) => self.abort_dots(),
            _ => (),
        }
    }

    fn refresh_home_status(&mut self, now: u64) {
        let Some(selector) = &self.selector else {
            return;
        };
        if now < self.next_home_update_ms {
            return;
        }
        self.next_home_update_ms = now.saturating_add(HOME_STATUS_INTERVAL_MS);
        self.home_status = HomeStatus {
            dots_window_present: selector.ui.window_present(),
            dji_capture_present: self.probe.dji_capture_present(),
        };
    }

    fn next_wait_ms(&self) -> u64 {
        let Some(selector) = &self.selector else {
            return WORKER_TICK_INTERVAL_MS;
        };
        if selector.queued_start.is_some() {
            return 0;
        }
        selector
            .machine
            .phase()
            .deadline()
            .map_or(WORKER_TICK_INTERVAL_MS, |due| {
                due.saturating_sub(self.now_ms())
                    .min(WORKER_TICK_INTERVAL_MS)
            })
    }

    fn process_selector_result(&mut self, event: EngineEvent) {
        // The selection/stop came from a physical press already counted when
        // the selector received it. Only record its result here.
        let presses = self.press_seq;
        self.process_event(event);
        self.press_seq = presses;
    }

    /// [`RuntimeWorker::tick`] を、指定した時刻（起動からの経過 ms）として行う。
    pub fn tick_at(&mut self, now: u64) {
        let pending_start = self
            .selector
            .as_ref()
            .is_some_and(|s| s.queued_start.is_some());
        // 表示の猶予が切れたことは、この時計が進むことで公開側（変化の判定）に伝わる。
        self.display_clock_ms = self.display_clock_ms.max(now);
        let events = self.engine.tick(now);
        self.process_events(events);
        let events = self.engine.poll();
        self.process_events(events);
        self.tick_selector(now, pending_start);
        self.collect_intents_at(now);
        self.refresh_home_status(now);
        self.observe_skydive(now);
        // 接続構成・帰属・モードの変化に追従して抑止ゲートのポリシーを更新し、
        // フックの設置/解除と順序・抑止の統計ログを反映する。
        self.refresh_volume_suppression();
    }

    /// What the lower button controls is about to become `target`.
    fn button_target_changes(&mut self, target: ButtonTarget) {
        if target == self.engine.config().selector.target {
            return;
        }
        if target == ButtonTarget::Skydive {
            // Skydive only: from now on every press is a Skydive single
            // press and nothing is shown on screen. Nothing of the selector
            // may go on unseen, so it all ends here: the picker, a notice, a
            // start that was chosen but not made yet, and a Dot dictation
            // (stopped without sending anything).
            self.cancel_selector();
            return;
        }
        // An open picker (or its preview) belongs to the old setting. A Dot
        // session that is running is left alone: the next press still ends
        // it.
        if let Some(selector) = &mut self.selector {
            if matches!(selector.machine.phase(), SelectorPhase::Selecting { .. }) {
                selector.machine.cancel();
                selector.owner = None;
            }
        }
    }

    /// 編集後の設定をエンジンへ反映する（再読み込み時）。
    fn apply_config(&mut self, config: AppConfig) {
        let mut normalized = config;
        normalized.normalize();
        self.button_target_changes(normalized.selector.target);
        self.engine
            .set_selector_settings(normalized.selector.clone());
        self.engine.set_overlay_settings(normalized.overlay);
        self.engine.set_language(normalized.language);

        // ファイルの `master_enabled` は読まない（このアプリでは常に有効。
        // [`RuntimeWorker::new`] を参照）。
        // `suppress_dji_volume_up` もユーザー設定にしない。下ボタンで Skydive を
        // 操作できる間（受信機接続済み＋操作 ON）は、設定なしで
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
        // 受信機ごとの「下ボタンで操作する」: 再読み込みでは、ファイルに書かれている
        // 受信機の ON/OFF を反映する。ファイルに無い受信機（古い版が保存した・壊れて
        // 既定値に戻った等）は今の状態のままにする。許可の手順は無いので、記録の無い
        // 受信機は ON として扱う。
        let stored: Vec<(String, bool)> = normalized
            .receiver_consents
            .iter()
            .map(|(key, record)| (key.clone(), record.button_control))
            .collect();
        for (key, button_control) in stored {
            let events = self
                .engine
                .set_receiver_button_control(&key, button_control);
            self.process_events(events);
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
            // 受信機単位のスイッチは上で反映済み（TX 個体のプロファイルは使わない）。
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
                trf!(
                    "起動ショートカットの設定値が不正なため反映しません: {err}",
                    "The launch shortcut setting is invalid and wasn't applied: {err}"
                ),
            ),
        }
    }

    /// DJI 音量＋抑止ゲートのポリシー更新・フック設置/解除・統計ログをまとめて行う.
    ///
    /// - ゲートのポリシー: `suppress_dji_volume_up`（設定項目ではなく常に true）&&
    ///   「下ボタンで操作する」が ON で、押下が現在の接続構成で有効に処理される
    ///   (fail-closed)。
    /// - `WH_KEYBOARD_LL` フック: 実機ライブアダプタが共有ゲートを公開していて、
    ///   かつ上と同じ条件のときだけ設置する。下ボタンで Skydive を操作できない
    ///   とき（操作 OFF・受信機未接続）と終了時は必ず `UnhookWindowsHookEx`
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
                                tr!(
                                    "音量アップの自動抑止フックを設置しました（WH_KEYBOARD_LL: VK_VOLUME_UP の押下のみ判定し、他キーは即時素通し）",
                                    "Installed the automatic volume-up blocking hook (WH_KEYBOARD_LL: only VK_VOLUME_UP key presses are examined; other keys pass straight through)"
                                ),
                            );
                        }
                        Err(err) => {
                            let delay_ms = self.hook_backoff.failed(now_ms);
                            self.push_log(
                                true,
                                trf!(
                                    "{err}（{} 秒後にもう一度試します）",
                                    "{err} (will try again in {} seconds)",
                                    delay_ms / 1000
                                ),
                            );
                        }
                    }
                }
            } else if !should_hook && self.volume_hook.is_some() {
                self.stop_volume_hook();
                self.push_log(
                    false,
                    tr!(
                        "音量アップの自動抑止フックを解除しました（UnhookWindowsHookEx）",
                        "Removed the automatic volume-up blocking hook (UnhookWindowsHookEx)"
                    ),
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
                trf!(
                    "DJI 音量＋を抑止しました（VK_VOLUME_UP {} 回。累計 {} 回）",
                    "Blocked DJI volume-up (VK_VOLUME_UP: {} this time, {} in total)",
                    stats.suppressed - previous.suppressed,
                    stats.suppressed
                ),
            );
        }
        if stats.ll_before_hid > previous.ll_before_hid {
            self.push_log(
                false,
                trf!(
                    "DJI 押下より先に音量＋が届いたため、今回は抑止しませんでした（差 {} ms、累計 {} 回）",
                    "Volume-up arrived before the DJI press, so it wasn't blocked this time (gap {} ms, {} in total)",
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
        // ゼロドライバー HID 単体運用: RX 単位の手動登録は TX1 カードにだけ対応する。
        if slot == TxSlot::Tx1 && self.connected_rx.len() == 1 {
            if let Some(tx_id) = self.engine.rx_manual_binding(rx_id) {
                return Some(tx_id);
            }
        }
        // 受信機単位（TX 個体を特定しない）は TX1 カードに対応する。エンジンの帰属と
        // 同じく、TX 個体の観測がないときだけ使う。許可の手順は無く、受信機が
        // つながっていれば最初から使える。
        if slot == TxSlot::Tx1 && self.engine.observations().is_empty() {
            if let Some(scope) = TxId::receiver_scope(rx_id) {
                return Some(scope);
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
        if matches!(
            command,
            RuntimeCommand::PowerSuspend
                | RuntimeCommand::PowerResume
                | RuntimeCommand::Shutdown
                | RuntimeCommand::SetReceiverButtonControl(false)
                | RuntimeCommand::SetDryRun(_)
                | RuntimeCommand::ToggleDryRun
        ) {
            self.cancel_selector();
        }
        self.handle_command_inner(command);
        // 設定・操作の ON/OFF・モード変更を抑止ゲートとフックへ即座に反映する。
        self.refresh_volume_suppression();
    }

    fn handle_command_inner(&mut self, command: RuntimeCommand) {
        match command {
            RuntimeCommand::SetSelectorSettings(mut settings) => {
                settings.normalize();
                self.button_target_changes(settings.target);
                self.engine.set_selector_settings(settings);
                self.persist_config();
                self.push_log(
                    false,
                    tr!(
                        "セレクターと Dot の設定を保存しました",
                        "Selector and Dot settings saved"
                    ),
                );
            }
            RuntimeCommand::SetLanguage(language) => {
                if self.engine.config().language != language {
                    self.engine.set_language(language);
                    self.persist_config();
                }
            }
            RuntimeCommand::UpdateOverlay(change) => {
                let before = self.engine.config().overlay;
                let after = change.apply(before);
                if after != before {
                    self.engine.set_overlay_settings(after);
                    self.persist_config();
                    self.push_log(
                        false,
                        tr!(
                            "画面の案内の設定を保存しました",
                            "On-screen prompt settings saved"
                        ),
                    );
                }
            }
            RuntimeCommand::PreviewSelector => {
                let now = self.now_ms().max(self.display_clock_ms);
                if let Some(selector) = &mut self.selector {
                    selector.machine.preview(now, &self.engine.config().selector);
                }
            }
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
                        tr!(
                            "Dry-Run を有効にしました（状態読み取りと意図ログのみ。実際の操作は行いません）",
                            "Dry run turned on (state is read and intent is logged only; no real actions are performed)"
                        )
                    } else {
                        tr!(
                            "Dry-Run を無効にしました（Live: 確認できた操作のみ実行）",
                            "Dry run turned off (Live: only actions that can be confirmed are performed)"
                        )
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
                    trf!(
                        "{} は個体が確認されていないため操作モードを変更できません（通常/Skydive の切替は確認後に行えます）",
                        "Can't change the control mode of {} because the unit isn't verified (you can switch between Normal and Skydive once it is verified)",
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
                    trf!(
                        "{} は個体が確認されていないため操作モードを変更できません",
                        "Can't change the control mode of {} because the unit isn't verified",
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
                            trf!(
                                "{} の表示名を保存しました（ユーザー任意の名前。個体認識には使用しません）",
                                "Display name of {} saved (a name of your choice; it isn't used to identify the unit)",
                                crate::model::tx_slot_label(slot)
                            ),
                        );
                        self.persist_config();
                    }
                }
                None => self.push_log(
                    true,
                    trf!(
                        "{} は個体が確認されていないため表示名を変更できません（手動登録後に設定できます）",
                        "Can't change the display name of {} because the unit isn't verified (you can set it after manual registration)",
                        crate::model::tx_slot_label(slot)
                    ),
                ),
            },
            RuntimeCommand::ReconfirmAndRegister { slot } => {
                let Some(rx_id) = self.connected_rx.first().cloned() else {
                    self.push_log(
                        true,
                        tr!(
                            "RX が接続されていないため手動登録できません",
                            "Can't register manually because no receiver is connected"
                        ),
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
                                trf!(
                                    "{} を HID 単体の RX 手動登録として登録しました: {label}（{tx_id:?}。RX 再接続・2 台接続・スリープ復帰で自動解除されます）",
                                    "Registered {} as a per-receiver manual registration for HID-only use: {label} ({tx_id:?}; removed automatically when the receiver reconnects, a second receiver connects, or the PC wakes from sleep)",
                                    crate::model::tx_slot_label(slot)
                                ),
                            ),
                            Err(err) => self.push_log(
                                true,
                                trf!(
                                    "{} の RX 手動登録を拒否しました: {err}",
                                    "Per-receiver manual registration of {} was refused: {err}",
                                    crate::model::tx_slot_label(slot)
                                ),
                            ),
                        }
                        return;
                    }
                    self.push_log(
                        true,
                        trf!(
                            "{} の観測がないため手動登録できません",
                            "Can't register {} manually because it hasn't been observed",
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
                        trf!(
                            "{} を再確認し手動登録しました: {label}（{tx_id:?}）",
                            "Re-checked {} and registered it manually: {label} ({tx_id:?})",
                            crate::model::tx_slot_label(slot)
                        ),
                    ),
                    Err(err) => self.push_log(
                        true,
                        trf!(
                            "{} の手動登録を拒否しました: {err}",
                            "Manual registration of {} was refused: {err}",
                            crate::model::tx_slot_label(slot)
                        ),
                    ),
                }
            }
            RuntimeCommand::ClearBinding { slot } => {
                let Some(rx_id) = self.connected_rx.first().cloned() else {
                    self.push_log(
                        true,
                        tr!(
                            "RX が接続されていないため解除できません",
                            "Can't remove the registration because no receiver is connected"
                        ),
                    );
                    return;
                };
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
                        trf!(
                            "{} の手動登録を解除しました",
                            "Manual registration of {} removed",
                            crate::model::tx_slot_label(slot)
                        ),
                    );
                } else {
                    self.push_log(
                        true,
                        trf!(
                            "{} に解除できる手動登録はありません",
                            "{} has no manual registration to remove",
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
                        tr!(
                            "Skydive 起動ショートカットを未設定にしました（自動ではキーを押しません）",
                            "Skydive launch shortcut cleared (no keys will be pressed automatically)"
                        ),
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
                                trf!(
                                    "Skydive 起動ショートカットを {canonical} に設定しました",
                                    "Skydive launch shortcut set to {canonical}"
                                ),
                            );
                        }
                        Err(err) => self.push_log(
                            true,
                            trf!(
                                "起動ショートカットを解釈できません（保存しませんでした）: {err}",
                                "The launch shortcut isn't valid (not saved): {err}"
                            ),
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
                    trf!(
                        "二連続押下の判定窓を {effective} ms に設定しました（150〜800 ms に正規化）",
                        "Double-press window set to {effective} ms (kept within 150 to 800 ms)"
                    ),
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
                        tr!(
                            "二連続押下を実機確認済みとして有効にしました（短押しと二連続押下が発火対象）",
                            "Double press turned on as verified on the device (short presses and double presses both trigger)"
                        )
                    } else {
                        tr!(
                            "二連続押下を未確認に戻しました（短押しのみ発火。保留中の二連続は取り消します）",
                            "Double press set back to unverified (only short presses trigger; a pending double press is canceled)"
                        )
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
                        tr!(
                            "「作業中の1回押しで停止」を ON にしました（タスク実行中の下側単押しは Stop Skydive、その他の状態は従来のトグル、Unknown は無操作）",
                            "\"Press once to stop a task\" turned on (a single lower-button press while a task is running stops the Skydive task; other states toggle as before; Unknown does nothing)"
                        )
                    } else {
                        tr!(
                            "「作業中の1回押しで停止」を OFF にしました（タスク実行中の下側単押しは従来どおり無操作）",
                            "\"Press once to stop a task\" turned off (a single lower-button press while a task is running does nothing, as before)"
                        )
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
                    trf!(
                        "Skydive タスク停止の実行結果: {result:?}",
                        "Result of stopping the Skydive task: {result:?}"
                    ),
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
                            tr!(
                                "自動起動を ON にしました（HKCU\\...\\Run に登録。ユーザー操作による明示設定）",
                                "Start with Windows turned on (registered under HKCU\\...\\Run; set explicitly by the user)"
                            )
                        } else {
                            tr!(
                                "自動起動を OFF にしました（HKCU\\...\\Run から削除）",
                                "Start with Windows turned off (removed from HKCU\\...\\Run)"
                            )
                        },
                    );
                }
                Err(err) => self.push_log(
                    true,
                    trf!(
                        "自動起動の設定に失敗しました: {err}",
                        "Couldn't change the Start with Windows setting: {err}"
                    ),
                ),
            },
            RuntimeCommand::ToggleAutostart => {
                let current = match self.autostart.is_enabled() {
                    Ok(value) => value,
                    Err(err) => {
                        self.push_log(
                            true,
                            trf!(
                                "自動起動の状態を取得できません: {err}",
                                "Couldn't read the Start with Windows setting: {err}"
                            ),
                        );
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
                        trf!(
                            "匿名診断レポートを保存しました（音声なし）: {}",
                            "Anonymized diagnostic report saved (no audio): {}",
                            path.display()
                        ),
                    ),
                    Err(err) => self.push_log(true, err),
                }
            }
            RuntimeCommand::PowerSuspend => {
                self.push_log(
                    false,
                    tr!(
                        "スリープ移行を検知しました。待機中のジェスチャーをキャンセルします",
                        "The PC is going to sleep. Canceling pending gestures"
                    ),
                );
                let events = self.engine.on_system_suspend();
                self.process_events(events);
            }
            RuntimeCommand::PowerResume => {
                self.launch_display_hold = None;
                self.push_log(
                    false,
                    tr!(
                        "スリープ復帰を検知しました。Listen-Guard に安全通知します（アプリ所有の聞き取りのみ停止試行）",
                        "Wake from sleep detected. Sending a safety notification to Listen-Guard (it only tries to stop listening that this app started)"
                    ),
                );
                self.reset_topology();
                self.refresh_detection(false, tr!("スリープ復帰後プローブ", "Probe after wake"));
                self.refresh_skydive_now();
            }
            RuntimeCommand::DeviceChanged => {
                self.engine.adapter_mut().refresh_devices();
                self.refresh_detection(true, tr!("デバイス変化後プローブ", "Probe after device change"));
                self.refresh_skydive_now();
            }
            RuntimeCommand::ReloadConfig => {
                let result = storage::load_config(&self.config_path);
                if let Some(notice) = result.status.notice(&self.config_path) {
                    self.push_log(result.status.is_warning(), notice);
                } else {
                    self.push_log(false, tr!("設定ファイルを再読み込みしました", "Settings file reloaded"));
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
            RuntimeCommand::SetReceiverButtonControl(enabled) => {
                let Some(rx_id) = self.engine.sole_receiver().map(str::to_string) else {
                    self.push_log(
                        true,
                        tr!(
                            "受信機が 1 台だけつながっているときに切り替えられます",
                            "This can be switched only while exactly one receiver is connected"
                        ),
                    );
                    return;
                };
                let events = self.engine.set_receiver_button_control(&rx_id, enabled);
                self.process_events(events);
            }
            RuntimeCommand::SetMaxListeningMinutes(minutes) => {
                self.engine.set_max_listening_minutes(minutes);
                let text = match self.engine.config().max_listening_minutes {
                    Some(minutes) => trf!(
                        "聞き取りの上限時間を {minutes} 分にしました（このアプリが始めた聞き取りだけを自動で止めます）",
                        "Listening time limit set to {minutes} min (only listening that this app started is stopped automatically)"
                    ),
                    None => tr!("聞き取りの上限時間を無効にしました", "Listening time limit turned off").to_string(),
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
                        // 接続の結果を画面へ出してから試す（run_pending_warm_up）。
                        self.warm_up_pending = true;
                        (
                            false,
                            trf!(
                                "Skydive 操作ヘルパーに接続しました（PID {pid}）。Skydive の操作（マイク開始/停止・タスク停止）はこのヘルパー経由で行います。",
                                "Connected to the Skydive control helper (PID {pid}). Skydive actions (starting and stopping the mic, stopping the task) go through this helper."
                            ),
                        )
                    }
                    HelperEnableOutcome::Cancelled => {
                        let text = tr!(
                            "UAC の確認がキャンセルされました。Skydive は操作しません。",
                            "The UAC prompt was canceled. Skydive isn't controlled."
                        )
                        .to_string();
                        self.helper_notice = Some(text.clone());
                        (true, text)
                    }
                    HelperEnableOutcome::NotFound => {
                        let text = tr!(
                            "このアプリ自身の実行ファイルが見つかりません。アプリを再起動してください。",
                            "This app's own executable wasn't found. Restart the app."
                        )
                        .to_string();
                        self.helper_notice = Some(text.clone());
                        (true, text)
                    }
                    HelperEnableOutcome::Rejected(detail) => {
                        let text =
                            trf!(
                                "Skydive 操作ヘルパーの接続確認に失敗しました（{detail}）。",
                                "Couldn't verify the connection to the Skydive control helper ({detail})."
                            );
                        self.helper_notice = Some(text.clone());
                        (true, text)
                    }
                    HelperEnableOutcome::Failed(detail) => {
                        let text = trf!(
                            "Skydive 操作ヘルパーを起動できませんでした（{detail}）。",
                            "Couldn't start the Skydive control helper ({detail})."
                        );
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
                    tr!(
                        "Skydive 操作ヘルパーを切断しました（Shutdown 送信。Skydive の操作は無効に戻ります）。",
                        "Disconnected the Skydive control helper (Shutdown sent; Skydive control is off again)."
                    ),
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
                        tr!(
                            "音量アップの自動抑止フックを解除しました（UnhookWindowsHookEx: アプリ終了）",
                            "Removed the automatic volume-up blocking hook (UnhookWindowsHookEx: app exit)"
                        ),
                    );
                }
                self.push_log(
                    false,
                    tr!(
                        "アプリ終了の安全通知を実行します（アプリ所有の聞き取りのみ停止試行）",
                        "Sending the app-exit safety notification (it only tries to stop listening that this app started)"
                    ),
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
        if let EngineEvent::SelectorPress {
            rx_instance_id,
            tx_id,
        } = event
        {
            self.selector_pressed(PressScope {
                rx: rx_instance_id,
                tx: tx_id,
            });
            return;
        }
        if matches!(
            &event,
            EngineEvent::ReceiverConnected { .. } | EngineEvent::ReceiverDisconnected { .. }
        ) {
            self.cancel_selector();
        }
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
            EngineEvent::GateDenied { .. } | EngineEvent::ButtonIgnored { .. } => {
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
            } => trf!(
                "ボタン操作 {action:?} ({tx_id:?}) → {outcome:?}",
                "Button action {action:?} ({tx_id:?}) → {outcome:?}"
            ),
            EngineEvent::GateDenied { denial, action, .. } => {
                trf!(
                    "入力は実行されませんでした: {action:?} / {denial:?}",
                    "Input was not acted on: {action:?} / {denial:?}"
                )
            }
            EngineEvent::ButtonIgnored { button, action, .. } => {
                trf!(
                    "AI 操作の対象外のボタン入力を無視しました: {button:?} {action:?}",
                    "Ignored input from a button that isn't used for AI control: {button:?} {action:?}"
                )
            }
            EngineEvent::GestureCancelled { reason, .. } => {
                trf!("ジェスチャーをキャンセルしました: {reason:?}", "Gesture canceled: {reason:?}")
            }
            EngineEvent::Guard(guard) => self.apply_guard_event(guard),
            EngineEvent::MasterSwitchChanged { enabled } => {
                trf!(
                    "マスター: {}",
                    "Master: {}",
                    if *enabled {
                        tr!("有効", "on")
                    } else {
                        tr!("無効（一時停止中）", "off (paused)")
                    }
                )
            }
            EngineEvent::ModeChanged { tx_id, mode } => {
                trf!(
                    "操作モードを変更しました: {tx_id:?} → {mode:?}",
                    "Control mode changed: {tx_id:?} → {mode:?}"
                )
            }
            EngineEvent::ReceiverConnected { rx_instance_id } => {
                if !self.connected_rx.contains(rx_instance_id) {
                    self.connected_rx.push(rx_instance_id.clone());
                }
                let kind = crate::model::RxKind::from_instance_id(rx_instance_id);
                trf!(
                    "RX が接続されました: {} ({rx_instance_id})",
                    "Receiver connected: {} ({rx_instance_id})",
                    kind.label()
                )
            }
            EngineEvent::ReceiverDisconnected { rx_instance_id } => {
                self.connected_rx.retain(|id| id != rx_instance_id);
                trf!("RX が切断されました: {rx_instance_id}", "Receiver disconnected: {rx_instance_id}")
            }
            EngineEvent::ReceiverInfo(info) => trf!(
                "RX 情報を受信しました: {:?}",
                "Receiver info received: {:?}",
                info.model
            ),
            EngineEvent::AudioRouting { status, .. } => {
                trf!("音声経路テレメトリを受信しました: {status:?}", "Audio routing telemetry received: {status:?}")
            }
            EngineEvent::ProtocolUnknown { detail, .. } => {
                trf!(
                    "未記載の入力を受信しました（操作には使いません）: {detail}",
                    "Received an undocumented input (not used for control): {detail}"
                )
            }
            EngineEvent::UnrelatedUsbIgnored { .. } => {
                tr!(
                    "対象外の USB デバイスを無視しました",
                    "Ignored an unrelated USB device"
                )
                .to_string()
            }
            EngineEvent::ManualBindingsRevoked { count } => {
                self.binding_revocations += 1;
                trf!("手動登録を {count} 件解除しました", "Manual registrations removed: {count}")
            }
            EngineEvent::AdapterError { message } => trf!(
                "アダプタエラー: {message}",
                "Adapter error: {message}"
            ),
            EngineEvent::TxTelemetry { telemetry, .. } => trf!(
                "マイクの状態情報（電池など）を受信しました: {} 台分",
                "Mic status (battery and so on) received. Mics reported: {}",
                telemetry.len()
            ),
            EngineEvent::ReceiverButtonControlChanged { enabled, .. } => trf!(
                "「下ボタンで操作する」を{}にしました",
                "\"Use the lower button\" turned {}",
                if *enabled { tr!("オン", "on") } else { tr!("オフ", "off") }
            ),
            EngineEvent::ListeningStartConfirmedLate { .. } => {
                tr!(
                    "Skydive の聞き取り開始を確認しました（押下の直後には確認できませんでしたが、その後に始まりました。このアプリが始めた聞き取りとして扱います）",
                    "Confirmed that Skydive started listening (it couldn't be confirmed right after the press, but listening began afterwards; it is treated as listening started by this app)"
                )
                .to_string()
            }
            other => trf!("イベント: {other:?}", "Event: {other:?}"),
        };
        self.push_log(warning, text);
        if persist {
            // 「下ボタンで操作する」の ON/OFF は、アプリ再起動・スリープ・再接続の後も残るよう保存する。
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
                trf!(
                    "Listen-Guard: {} — {target} の聞き取りを停止しました（確認済み）",
                    "Listen-Guard: {} — stopped listening in {target} (verified)",
                    crate::model::guard_trigger_label(*trigger)
                )
            }
            GuardEvent::StopUnconfirmed {
                trigger,
                target,
                detail,
            } => {
                self.raise_guard_warning(*trigger, target, detail);
                trf!(
                    "Listen-Guard 警告: {} — {target} の聞き取り停止を確認できませんでした（{detail}）",
                    "Listen-Guard warning: {} — couldn't confirm that listening stopped in {target} ({detail})",
                    crate::model::guard_trigger_label(*trigger)
                )
            }
            GuardEvent::NoOp { trigger, reason } => {
                if reason.to_ascii_lowercase().contains("unknown") {
                    self.raise_guard_warning(*trigger, "", reason);
                }
                trf!(
                    "Listen-Guard: {} — 操作なし（{reason}）",
                    "Listen-Guard: {} — no action ({reason})",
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
        // Skydive のプロセスが無く、アプリを起動して待った押下（最長で十数秒）。
        let opened_app = records.iter().any(|record| {
            record.action == "start_listening"
                && !record.dry_run
                && record.app_launch.is_some()
                && !matches!(record.result, TargetResult::Rejected(_))
        });
        for record in &records {
            let view = ActionResultView {
                action: record.action,
                state_before: record.state_before,
                dry_run: record.dry_run,
                shortcut: record.shortcut.clone(),
                app_launch: record.app_launch.clone(),
                result: record.result.clone(),
                timestamp_ms: self.now_ms(),
            };
            let warning = matches!(view.result, TargetResult::Unconfirmed(_));
            let summary = view.summary();
            self.last_result = Some(view);
            self.push_log(warning, summary);
        }
        let arm_launch_hold = records.last().and_then(|last| {
            // 起動ショートカットでも、アプリの起動でも同じ（Skydive を呼び出した開始）。
            if last.action == "start_listening"
                && !last.dry_run
                && last.launched()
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
        if opened_app {
            self.after_app_launch(&records);
        }
    }

    /// アプリを起動して待った押下のあと始末。
    ///
    /// * 待っている間に押された下ボタンは実行しない（何も起きないように見えて
    ///   もう 1 回押した分が、起動した直後の聞き取りを止めてしまうため）。
    ///   接続や電池などの通知はそのまま処理する。
    /// * アプリは起動したが、昇格した Skydive の画面に届かないとき（UIPI）は、
    ///   「開始を確認できませんでした」ではなく、次にすること（「Skydive に接続…」）を伝える。
    fn after_app_launch(&mut self, records: &[IntentRecord]) {
        let (events, dropped) = self.engine.poll_discarding_buttons();
        self.process_events(events);
        if dropped > 0 {
            self.push_log(
                false,
                trf!(
                    "Skydive の起動を待つ間に押された下ボタン {dropped} 回は実行しませんでした（起動直後の聞き取りを止めないため）",
                    "Ignored {dropped} lower-button press(es) made while Skydive was starting, so the new listening session isn't stopped."
                ),
            );
        }
        let unconfirmed = records
            .last()
            .is_some_and(|last| matches!(last.result, TargetResult::Unconfirmed(_)));
        if unconfirmed && self.skydive_permission_required() {
            self.last_feedback = Some(PressFeedback::warning(
                smb_core::status::skydive_permission_required_message(),
            ));
        }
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
    refocus_seq: u64,
    press_seq: u64,
    press_tx: Option<TxId>,
    language: smb_core::i18n::Language,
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
                match command_rx.recv_timeout(Duration::from_millis(worker.next_wait_ms())) {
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
                        // 「Skydive に接続…」の結果を出した後で、未起動の Skydive を
                        // あらかじめ起動する（起動待ちの間も画面は「接続済み」）。
                        if worker.run_pending_warm_up() {
                            publisher.publish_if_changed(&worker, &thread_shared, &notifier);
                        }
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
        .expect(tr!(
            "ワーカースレッドを起動できませんでした",
            "Couldn't start the worker thread"
        ));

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
        home: HomeStatus::default(),
        selector: crate::model::SelectorView::default(),
        config: options.config.clone(),
        dry_run: options.dry_run,
        diagnostic_mode: options.diagnostic_mode,
        receiver: None,
        audio_routing: None,
        observations: Vec::new(),
        attributions: Vec::new(),
        rx_manual_binding: None,
        rx_manual_registration_available: false,
        skydive: StateReport::unreadable(tr!(
            "ワーカー起動待ち",
            "Waiting for the worker to start"
        )),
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
            enable_selector: false,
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
        // 「一時停止」は無い。受信機がつながっていないので、切り替えるものはまだ無い
        // （つなげば最初からオンで使える）。
        assert!(snapshot.master_enabled);
        assert!(!snapshot.button_control.available);
        assert!(snapshot.button_control.enabled);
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

        // 確認済みの TX は最初からオン（何も保存されていなくてもオン）。
        let tx_id = TxId::hardware_serial("TXA00000000001").unwrap();
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.tx_cards[0].mode, TxMode::Skydive);
        assert!(snapshot.tx_cards[0].can_toggle_mode);
        assert!(snapshot.tx_cards[0].summary_line().contains("Skydive"));
        assert_eq!(snapshot.rx.recognized_tx_count, 1);
        assert!(worker.engine().config().tx_profile(&tx_id).is_none());

        // カードのスイッチでオフにでき、設定ファイルへ保存される。
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Normal);
        let loaded = storage::load_config(&dir.config_path());
        assert_eq!(loaded.config.tx_mode(&tx_id), TxMode::Normal);

        // もう一度切り替えるとオンに戻り、それも保存される。
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Skydive);
        let loaded = storage::load_config(&dir.config_path());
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

        // 手動登録した個体は登録した時点でオン。カードのスイッチで切り替えられる。
        assert_eq!(card.mode, TxMode::Skydive);
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Normal);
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
        let config = AppConfig::default();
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

    /// 待機中（緑）まで進めたワーカーと、200ms 周期で進める時計。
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
            enable_selector: false,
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

    // ----- M1 Wave 1: 受信機単位の操作・フィードバック・テレメトリ -----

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
    fn a_connected_receiver_works_from_the_first_press_and_across_resume_and_restart() {
        use smb_core::status::{BridgeVisualState, FeedbackKind};

        let dir = TempDir::new("no-permission-step");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, CONSENT_RX);

        // 許可の手順は無い。つないだ時点で緑になり、スイッチはオンで切り替えられる。
        let snapshot = worker.snapshot();
        assert!(snapshot.button_control.available);
        assert!(snapshot.button_control.enabled);
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);
        assert_eq!(
            snapshot.tx_cards[0].identity,
            crate::model::IdentityBadge::ReceiverConsent
        );
        assert!(worker.engine().config().receiver_consents.is_empty());

        // 最初の押下から Skydive を操作できる。
        press_rx_hid(&mut worker, CONSENT_RX, 1_000);
        assert_eq!(ui.calls(), vec!["start"]);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.status.state, BridgeVisualState::Listening);
        assert!(snapshot.listening_limit.remaining_ms.is_some());
        assert_eq!(
            snapshot.last_feedback.map(|f| f.kind),
            Some(FeedbackKind::Done)
        );
        // 使っただけでは、受信機について何も保存しない。
        assert!(worker.engine().config().receiver_consents.is_empty());
        assert!(saved_config(&dir).receiver_consents.is_empty());

        // スリープ復帰: アプリ所有の聞き取りは止めるが、受信機はそのまま使える。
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
        assert!(snapshot.button_control.enabled);
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);
        press_rx_hid(&mut worker, CONSENT_RX, 30_000);
        assert_eq!(ui.calls(), vec!["start", "stop", "start"]);
        press_rx_hid(&mut worker, CONSENT_RX, 40_000);
        assert_eq!(ui.calls(), vec!["start", "stop", "start", "stop"]);
        drop(worker);

        // アプリ再起動: 何も保存されていなくても、つなげばすぐ押せる。
        let ui = MockUi::idle();
        let mut restarted = worker_with(
            ui.clone(),
            MockSender::new(),
            saved_config(&dir),
            dir.config_path(),
        );
        connect_live_rx(&mut restarted, CONSENT_RX);
        assert!(restarted.snapshot().button_control.enabled);
        press_rx_hid(&mut restarted, CONSENT_RX, 1_000);
        assert_eq!(ui.calls(), vec!["start"]);
    }

    #[test]
    fn the_receiver_switch_is_explicit_and_saved() {
        use smb_core::status::NoActionReason;

        let dir = TempDir::new("receiver-switch");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );

        // 受信機が無いときは切り替えられない（何も保存しない）。
        worker.handle_command(RuntimeCommand::SetReceiverButtonControl(false));
        assert!(worker.engine().config().receiver_consents.is_empty());

        connect_live_rx(&mut worker, CONSENT_RX);
        // 最初からオン。オンのままオンにしても、何も変わらず何も保存しない。
        worker.handle_command(RuntimeCommand::SetReceiverButtonControl(true));
        assert!(worker.snapshot().button_control.enabled);
        assert!(worker.engine().config().receiver_consents.is_empty());

        // オフ: 押しても何もせず理由が届く。オフにしたことが保存される。
        worker.handle_command(RuntimeCommand::SetReceiverButtonControl(false));
        let snapshot = worker.snapshot();
        assert!(snapshot.button_control.available);
        assert!(!snapshot.button_control.enabled);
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

        // 既存の TX1 のモード切替は同じスイッチとして働く。
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert!(worker.snapshot().button_control.enabled);
        assert!(saved_config(&dir).receiver_button_control(CONSENT_RX));
        assert!(worker.engine().config().tx_profiles.is_empty());
        press_rx_hid(&mut worker, CONSENT_RX, 30_000);
        assert_eq!(ui.calls(), vec!["start"]);

        // 聞き取り中にオフ: アプリ所有の聞き取りを止め、その後の押下は何もしない。
        worker.handle_command(RuntimeCommand::SetReceiverButtonControl(false));
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        assert!(!saved_config(&dir).receiver_button_control(CONSENT_RX));
        press_rx_hid(&mut worker, CONSENT_RX, 40_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        drop(worker);

        // オフは再起動の後も残る（勝手にオンへ戻らない）。
        let ui = MockUi::idle();
        let mut restarted = worker_with(
            ui.clone(),
            MockSender::new(),
            saved_config(&dir),
            dir.config_path(),
        );
        connect_live_rx(&mut restarted, CONSENT_RX);
        assert!(!restarted.snapshot().button_control.enabled);
        press_rx_hid(&mut restarted, CONSENT_RX, 1_000);
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn reloading_a_missing_broken_or_older_config_never_turns_a_receiver_off() {
        let dir = TempDir::new("switch-reload");
        let mut worker = worker_with(
            MockUi::idle(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, CONSENT_RX);
        assert!(worker.snapshot().button_control.enabled);

        // 壊れたファイル（既定値へフォールバック）。
        std::fs::write(dir.config_path(), "{ this is not json").expect("write");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.snapshot().button_control.enabled);

        // ファイルが無い。
        std::fs::remove_file(dir.config_path()).expect("remove");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.snapshot().button_control.enabled);

        // 受信機ごとの項目を知らない古い版が保存したファイル。
        std::fs::write(
            dir.config_path(),
            r#"{"master_enabled":true,"tx_profiles":{},"double_tap_window_ms":350}"#,
        )
        .expect("write");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        let snapshot = worker.snapshot();
        assert!(snapshot.button_control.available);
        assert!(snapshot.button_control.enabled);
        assert_eq!(snapshot.listening_limit.max_minutes, Some(10));

        // 許可の手順があった版が保存したファイル（許可の時刻つき）。時刻は使わず、
        // スイッチだけをそのまま使う。
        let key = smb_core::identity::receiver_consent_key(CONSENT_RX).expect("key");
        std::fs::write(
            dir.config_path(),
            format!(
                r#"{{"receiver_consents":{{"{key}":{{"button_control":true,"consented_at_unix_ms":1798000000000,"display_name":null}}}}}}"#
            ),
        )
        .expect("write");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.snapshot().button_control.enabled);

        // ファイルに書かれている受信機の OFF は反映する。
        let mut edited = worker.engine().config().clone();
        assert!(edited.set_receiver_button_control(CONSENT_RX, false));
        edited.max_listening_minutes = Some(5);
        storage::save_config(&dir.config_path(), &edited).expect("save");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        let snapshot = worker.snapshot();
        assert!(snapshot.button_control.available);
        assert!(!snapshot.button_control.enabled);
        assert_eq!(snapshot.listening_limit.max_minutes, Some(5));

        // その後に項目の無いファイルを読んでも、オフのまま（勝手にオンへ戻さない）。
        std::fs::write(dir.config_path(), r#"{"master_enabled":true}"#).expect("write");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(!worker.snapshot().button_control.enabled);

        // ほかの受信機の項目は、つながっている受信機に影響しない。
        let mut other = worker.engine().config().clone();
        assert!(other.set_receiver_button_control(CONSENT_RX, true));
        assert!(other.set_receiver_button_control("some-other-receiver", false));
        storage::save_config(&dir.config_path(), &other).expect("save");
        worker.handle_command(RuntimeCommand::ReloadConfig);
        assert!(worker.snapshot().button_control.enabled);
        assert!(!worker
            .engine()
            .config()
            .receiver_button_control("some-other-receiver"));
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

    const TEST_DOTS_WINDOW: crate::dots::DotsWindow = crate::dots::DotsWindow {
        handle: 10,
        process: 12,
    };

    #[derive(Default)]
    struct DotsTrace {
        actions: Vec<crate::dots::DotsButton>,
        /// Ways ChatGPT was asked to show the dot.
        routes: Vec<crate::dots::DotRoute>,
        opened: usize,
        windows_checked: usize,
        control_reads: usize,
        no_window: bool,
        never_starts: bool,
        dictating: bool,
        separate_send: bool,
        send_ready: bool,
        /// ChatGPT offers "Cancel dictation" while dictating.
        cancel_button: bool,
        /// An ordinary chat is shown instead of the dot.
        other_chat: bool,
        /// The sidebar, with its entry for the dot, is shown.
        sidebar: bool,
        /// Asking ChatGPT to show the dot has no effect.
        stuck: bool,
        /// The dot's own message box: while it records, "Send" keeps its
        /// name and there is no separate "finish and send".
        plain_send: bool,
    }

    impl DotsTrace {
        fn read(&self) -> crate::dots::DotsControls {
            use crate::dots::{Availability, DotsButton, DotsControls};
            let mut controls = DotsControls::default();
            if self.other_chat {
                controls.see_button("音声チャットを開始", true);
            } else {
                controls.see_button("あなたのdotのプロフィールを開く", true);
            }
            if self.sidebar {
                controls.see_dot_entry(!self.other_chat, Availability::Ready);
            }
            if self.dictating && self.plain_send {
                controls.record(DotsButton::Cancel, true);
                controls.record(DotsButton::Send, true);
            } else if self.dictating {
                if self.cancel_button {
                    controls.record(DotsButton::Cancel, true);
                }
                controls.record(DotsButton::Stop, true);
                if !self.separate_send {
                    controls.record(DotsButton::FinishAndSend, true);
                }
            } else {
                controls.record(DotsButton::Dictate, true);
                controls.record(DotsButton::Send, self.send_ready);
            }
            controls
        }
    }

    struct SelectorDots(Arc<Mutex<DotsTrace>>);

    impl DotsUi for SelectorDots {
        fn window_present(&self) -> Option<bool> {
            let mut trace = self.0.lock().unwrap();
            trace.windows_checked += 1;
            Some(!trace.no_window)
        }

        fn open(&mut self) -> Result<crate::dots::DotsWindow, String> {
            let mut trace = self.0.lock().unwrap();
            trace.opened += 1;
            if trace.no_window {
                return Err("ChatGPT アプリが見つかりません。ChatGPT を起動してください".into());
            }
            Ok(TEST_DOTS_WINDOW)
        }

        fn controls(
            &mut self,
            window: crate::dots::DotsWindow,
        ) -> Result<crate::dots::DotsControls, String> {
            assert_eq!(window, TEST_DOTS_WINDOW);
            let mut trace = self.0.lock().unwrap();
            trace.control_reads += 1;
            if trace.no_window {
                return Err("Dot のウィンドウが閉じたか変わりました".into());
            }
            Ok(trace.read())
        }

        fn invoke(
            &mut self,
            window: crate::dots::DotsWindow,
            button: crate::dots::DotsButton,
            destination: crate::dots::DotsDestination,
        ) -> Result<(), String> {
            use crate::dots::DotsButton;
            assert_eq!(window, TEST_DOTS_WINDOW);
            // The lower button only ever dictates to the dot.
            assert_eq!(destination, crate::dots::DotsDestination::Dot);
            let mut trace = self.0.lock().unwrap();
            assert!(
                trace.read().allows(destination, button),
                "{button:?} is not allowed on this screen"
            );
            trace.actions.push(button);
            trace.dictating = button == DotsButton::Dictate && !trace.never_starts;
            Ok(())
        }

        fn toggle(&mut self, _: crate::dots::DotsWindow) -> Result<(), String> {
            panic!("the dictation shortcut is never sent when the destination is the dot");
        }

        fn navigate(
            &mut self,
            window: crate::dots::DotsWindow,
            route: crate::dots::DotRoute,
        ) -> Result<(), String> {
            assert_eq!(window, TEST_DOTS_WINDOW);
            let mut trace = self.0.lock().unwrap();
            assert!(trace.other_chat, "the dot is already shown");
            trace.routes.push(route);
            if !trace.stuck {
                trace.other_chat = false;
            }
            Ok(())
        }
    }

    fn selector_fixture(
        dir: &TempDir,
        ui: &MockUi,
        config: AppConfig,
    ) -> (TestWorker, Arc<Mutex<DotsTrace>>) {
        let trace = Arc::new(Mutex::new(DotsTrace::default()));
        let mut worker = worker_with(ui.clone(), MockSender::new(), config, dir.config_path());
        worker.enable_selector(Box::new(SelectorDots(Arc::clone(&trace))));
        worker
            .engine_mut()
            .adapter_mut()
            .connect_receiver(MOBILE_RX, None);
        worker.tick_at(1);
        (worker, trace)
    }

    /// The picker without a cancel window: a press right after Dot starts
    /// finishes it instead of cancelling it.
    fn beat_config() -> AppConfig {
        let mut config = enabled_config();
        config.selector.undo_ms = 0;
        config
    }

    /// The shipped defaults with the button set to `target`.
    fn target_config(target: ButtonTarget) -> AppConfig {
        let mut config = enabled_config();
        config.selector.target = target;
        config
    }

    fn target_fixture(
        dir: &TempDir,
        ui: &MockUi,
        target: ButtonTarget,
    ) -> (TestWorker, Arc<Mutex<DotsTrace>>) {
        selector_fixture(dir, ui, target_config(target))
    }

    /// Start Dot with the lower button at `at`; returns when it started.
    fn start_dots_with_the_button(worker: &mut TestWorker, target: ButtonTarget, at: u64) -> u64 {
        selector_press(worker, at);
        if target == ButtonTarget::Dots {
            return at;
        }
        // The picker: Dot is lit on the second beat.
        let second_beat = at + u64::from(worker.snapshot().selector_settings.beat_ms) + 100;
        selector_press(worker, second_beat);
        second_beat
    }

    fn notice(worker: &TestWorker) -> Option<Notice> {
        match worker.snapshot().selector.phase {
            SelectorPhase::Notice { notice, .. } => Some(notice),
            _ => None,
        }
    }

    fn selector_press(worker: &mut TestWorker, now: u64) {
        worker
            .engine_mut()
            .adapter_mut()
            .push_button(RawButtonEvent {
                rx_instance_id: MOBILE_RX.to_string(),
                tx_slot: None,
                button: ButtonKind::LowerLink,
                action: RawButtonAction::ShortPress,
                timestamp_ms: now,
                evidence: EventEvidence::Hid,
            });
        worker.tick_at(now);
    }

    #[test]
    fn home_refresh_detects_dots_without_opening_or_reading_the_window() {
        let dir = TempDir::new("home-dots-presence");
        let ui = MockUi::idle();
        let (mut worker, dots) = selector_fixture(&dir, &ui, enabled_config());
        assert_eq!(worker.snapshot().home.dots_window_present, Some(true));

        dots.lock().unwrap().no_window = true;
        worker.tick_at(HOME_STATUS_INTERVAL_MS);
        assert_eq!(worker.snapshot().home.dots_window_present, Some(true));
        assert_eq!(dots.lock().unwrap().windows_checked, 1);

        worker.tick_at(HOME_STATUS_INTERVAL_MS + 1);
        assert_eq!(worker.snapshot().home.dots_window_present, Some(false));
        let trace = dots.lock().unwrap();
        assert_eq!(trace.windows_checked, 2);
        assert_eq!(trace.opened, 0);
        assert_eq!(trace.control_reads, 0);
        assert!(trace.actions.is_empty());
    }

    #[test]
    fn selector_works_from_the_first_press_and_combined_uia_send_runs_once() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("selector-first-press");
        let ui = MockUi::idle();
        let (mut worker, dots) = selector_fixture(&dir, &ui, beat_config());
        // Nothing is stored for the receiver and no permission step ran: the
        // very first press brings the picker up.
        assert!(worker.engine().config().receiver_consents.is_empty());
        assert!(worker.snapshot().button_control.enabled);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert_eq!(dots.lock().unwrap().opened, 0);

        selector_press(&mut worker, 3_000);
        assert_ne!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        selector_press(&mut worker, 3_900);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsListening { .. }
        ));
        selector_press(&mut worker, 4_149);
        assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);
        selector_press(&mut worker, 4_150);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsSubmitted {
                submitted: true,
                ..
            }
        ));
        worker.tick_at(4_550);
        worker.tick_at(4_950);
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::FinishAndSend]
        );
        assert_eq!(dots.lock().unwrap().opened, 1);
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn missing_window_and_unconfirmed_start_never_enter_listening() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("selector-uia-start");
        let ui = MockUi::idle();
        let config = beat_config();
        let (mut worker, dots) = selector_fixture(&dir, &ui, config);
        dots.lock().unwrap().no_window = true;

        selector_press(&mut worker, 1_000);
        selector_press(&mut worker, 1_950);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert!(dots.lock().unwrap().actions.is_empty());

        {
            let mut trace = dots.lock().unwrap();
            trace.no_window = false;
            trace.never_starts = true;
        }
        selector_press(&mut worker, 3_000);
        selector_press(&mut worker, 3_950);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsStarting { .. }
        ));
        worker.tick_at(5_449);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsStarting { .. }
        ));
        worker.tick_at(5_450);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);
    }

    #[test]
    fn separate_stop_and_send_respects_delay_and_enabled_send() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("selector-uia-send");
        let ui = MockUi::idle();
        let mut config = beat_config();
        config.selector.dots_submit_key = smb_core::config::DotsSubmitKey::CtrlEnter;
        let (mut worker, dots) = selector_fixture(&dir, &ui, config);
        dots.lock().unwrap().separate_send = true;

        selector_press(&mut worker, 1_000);
        selector_press(&mut worker, 1_950);
        selector_press(&mut worker, 2_250);
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::Stop]
        );
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsPending { .. }
        ));
        worker.tick_at(2_650);
        assert_eq!(dots.lock().unwrap().actions.len(), 2);
        dots.lock().unwrap().send_ready = true;
        worker.tick_at(2_729);
        assert_eq!(dots.lock().unwrap().actions.len(), 2);
        worker.tick_at(2_730);
        worker.tick_at(3_500);
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::Stop, DotsButton::Send]
        );
    }

    #[test]
    fn skydive_selection_starts_after_overlay_closes_and_active_skydive_stops_directly() {
        let dir = TempDir::new("selector-skydive");
        let ui = MockUi::idle();
        let config = beat_config();
        let (mut worker, dots) = selector_fixture(&dir, &ui, config);
        selector_press(&mut worker, 1_000);
        selector_press(&mut worker, 1_200);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert!(ui.calls().is_empty());
        worker.tick_at(1_201);
        assert_eq!(ui.calls(), vec!["start"]);
        selector_press(&mut worker, 2_000);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        ui.set_state(UiState::TaskRunning);
        selector_press(&mut worker, 3_000);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert_eq!(ui.calls(), vec!["start", "stop", "stop_task"]);
        assert!(dots.lock().unwrap().actions.is_empty());
    }

    #[test]
    fn selector_preview_and_safety_cancellation_never_submit_dots() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("selector-cancel");
        let ui = MockUi::idle();
        let config = beat_config();
        let (mut worker, dots) = selector_fixture(&dir, &ui, config);

        worker.handle_command(RuntimeCommand::PreviewSelector);
        selector_press(&mut worker, 1_000);
        worker.tick_at(2_000);
        assert_eq!(dots.lock().unwrap().opened, 0);

        selector_press(&mut worker, 3_000);
        selector_press(&mut worker, 3_950);
        worker.handle_command(RuntimeCommand::PowerSuspend);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        worker.tick_at(4_500);
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::Stop]
        );

        dots.lock().unwrap().separate_send = true;
        selector_press(&mut worker, 5_000);
        selector_press(&mut worker, 5_950);
        selector_press(&mut worker, 6_250);
        dots.lock().unwrap().send_ready = true;
        worker
            .engine_mut()
            .adapter_mut()
            .disconnect_receiver(MOBILE_RX);
        worker.tick_at(6_650);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert_eq!(
            dots.lock().unwrap().actions,
            [
                DotsButton::Dictate,
                DotsButton::Stop,
                DotsButton::Dictate,
                DotsButton::Stop
            ]
        );
    }

    #[test]
    fn the_picker_is_the_default_and_closes_by_itself_without_starting_anything() {
        let dir = TempDir::new("picker-default");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        let beat = u64::from(worker.snapshot().selector_settings.beat_ms);

        selector_press(&mut worker, 1_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::Selecting { preview: false, .. }
        ));
        // Waiting is the way to cancel: both beats pass and nothing starts.
        worker.tick_at(1_000 + beat * 2 - 1);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::Selecting { .. }
        ));
        worker.tick_at(1_000 + beat * 2);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        worker.tick_at(9_000);
        assert!(ui.calls().is_empty());
        let trace = dots.lock().unwrap();
        assert_eq!((trace.opened, trace.control_reads), (0, 0));
        assert!(trace.actions.is_empty());
    }

    #[test]
    fn the_picker_starts_the_side_that_is_lit_in_the_chosen_order() {
        use crate::dots::DotsButton;
        for (order, first_is_dots) in [
            (smb_core::config::SelectorOrder::SkydiveFirst, false),
            (smb_core::config::SelectorOrder::DotsFirst, true),
        ] {
            let dir = TempDir::new("picker-order");
            let ui = MockUi::idle();
            let mut config = target_config(ButtonTarget::Both);
            config.selector.order = order;
            let (mut worker, dots) = selector_fixture(&dir, &ui, config);

            // A repeat right after the first press is ignored (a bounce).
            selector_press(&mut worker, 1_000);
            selector_press(&mut worker, 1_100);
            assert!(matches!(
                worker.snapshot().selector.phase,
                SelectorPhase::Selecting { .. }
            ));
            // First beat.
            selector_press(&mut worker, 1_300);
            worker.tick_at(1_301);
            if first_is_dots {
                assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);
                assert!(ui.calls().is_empty());
            } else {
                assert_eq!(ui.calls(), vec!["start"]);
                assert!(dots.lock().unwrap().actions.is_empty());
            }
        }
    }

    /// Everything a press leaves behind that the user can see or that later
    /// behaviour depends on.
    #[derive(Debug, PartialEq)]
    struct PressOutcome {
        calls: Vec<&'static str>,
        feedback: Option<PressFeedback>,
        presses: u64,
        screen_reads: usize,
        status: smb_core::status::BridgeStatus,
        skydive: crate::model::SkydiveStatusView,
        /// The time limit runs only for listening this app started.
        limit_running: bool,
        guard_warning: bool,
        /// The launch shortcuts that were sent.
        launches: Vec<String>,
    }

    /// What happens when Skydive is not on screen and has to be launched.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Launch {
        /// No launch shortcut is set.
        NoShortcut,
        /// The shortcut is sent and Skydive does not appear.
        NothingAppears,
        /// The shortcut is sent and Skydive appears, idle.
        Appears,
    }

    /// A press with the lower button, followed through to the end.
    struct PressFlow {
        /// After the first press.
        first: PressOutcome,
        first_phase: SelectorPhase,
        /// Where the first press opened the picker: after Skydive was
        /// chosen in it with a second press.
        chosen: Option<PressOutcome>,
    }

    /// One press at `at` on one Skydive screen. `target` is what the lower
    /// button controls; `None` is the engine alone, as in the original
    /// bridge that has no selector. Where the press opens the picker,
    /// Skydive is then chosen in it.
    fn press_flow(
        target: Option<ButtonTarget>,
        smart: bool,
        launch: Launch,
        at: u64,
        prepare: &dyn Fn(&MockUi),
    ) -> PressFlow {
        let dir = TempDir::new("single-press-equivalence");
        let ui = MockUi::idle();
        let mut config = target_config(target.unwrap_or_default());
        config.smart_single_press = smart;
        config.skydive_launch_shortcut =
            (launch != Launch::NoShortcut).then(|| "Ctrl+Shift+Space".to_string());
        let appearing = ui.clone();
        let (sender, launches) = MockSender::with_on_send(move || {
            if launch == Launch::Appears {
                appearing.set_state(UiState::Idle);
            }
        });
        let mut worker = worker_with(ui.clone(), sender, config, dir.config_path());
        let dots = Arc::new(Mutex::new(DotsTrace::default()));
        if target.is_some() {
            worker.enable_selector(Box::new(SelectorDots(Arc::clone(&dots))));
        }
        worker
            .engine_mut()
            .adapter_mut()
            .connect_receiver(MOBILE_RX, None);
        worker.tick_at(1);
        prepare(&ui);
        let reads = ui.snapshots();
        let outcome = |worker: &TestWorker| {
            let snapshot = worker.snapshot();
            // Dot is never operated by a press that is about Skydive.
            let trace = dots.lock().unwrap();
            assert_eq!((trace.opened, trace.control_reads), (0, 0));
            assert!(trace.actions.is_empty());
            (
                PressOutcome {
                    calls: ui.calls(),
                    feedback: snapshot.last_feedback,
                    presses: snapshot.press_seq,
                    screen_reads: ui.snapshots() - reads,
                    status: snapshot.status,
                    skydive: snapshot.skydive,
                    limit_running: snapshot.listening_limit.remaining_ms.is_some(),
                    guard_warning: snapshot.guard_warning.is_some(),
                    launches: launches.lock().unwrap().clone(),
                },
                snapshot.selector.phase,
            )
        };
        selector_press(&mut worker, at);
        let (first, first_phase) = outcome(&worker);
        let mut chosen = None;
        if matches!(first_phase, SelectorPhase::Selecting { .. }) {
            // Skydive is lit on the first beat.
            selector_press(&mut worker, at + 300);
            // The picker is gone at once, before Skydive is operated.
            assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
            worker.tick_at(at + 301);
            let (after, phase) = outcome(&worker);
            // Nothing is put on screen for Skydive, whatever came of it.
            assert_eq!(phase, SelectorPhase::Idle);
            chosen = Some(after);
        }
        PressFlow {
            first,
            first_phase,
            chosen,
        }
    }

    /// One press on one Skydive screen; also the selector phase after it.
    fn single_press_outcome(
        target: Option<ButtonTarget>,
        smart: bool,
        prepare: &dyn Fn(&MockUi),
    ) -> (PressOutcome, SelectorPhase) {
        let flow = press_flow(target, smart, Launch::NothingAppears, 1_000, prepare);
        (flow.first, flow.first_phase)
    }

    type PrepareScreen = Box<dyn Fn(&MockUi)>;

    /// Every Skydive screen the mock and the recorded fixtures can show.
    fn skydive_screens() -> Vec<(&'static str, PrepareScreen)> {
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;
        let state =
            |state: UiState| -> PrepareScreen { Box::new(move |ui: &MockUi| ui.set_state(state)) };
        let custom = |snapshot: smb_skydive::UiSnapshot| -> PrepareScreen {
            Box::new(move |ui: &MockUi| ui.set_custom(Some(snapshot.clone())))
        };
        vec![
            ("not running", state(UiState::NotRunning)),
            ("idle", state(UiState::Idle)),
            ("listening", state(UiState::Listening)),
            // The work pill with its Stop, microphone still open.
            ("task running", state(UiState::TaskRunning)),
            ("voice starting", state(UiState::StartingVoice)),
            ("composer listening", state(UiState::ComposerListening)),
            // Work started from the composer: only the composer's Stop.
            ("composer work", custom(fixtures::composer_work_starting())),
            // The work pill with a task title, microphone released.
            (
                "task with a title",
                custom(fixtures::task_running("Report")),
            ),
            (
                "voice connecting",
                custom(fixtures::composer_voice(
                    "Cancel voice connection",
                    CaptureState::Inactive,
                )),
            ),
            ("standby", custom(fixtures::standby())),
            (
                "unreadable, microphone open",
                Box::new(|ui: &MockUi| ui.set_uipi_blocked()),
            ),
            (
                "unreadable, microphone closed",
                custom(fixtures::blocked_by_integrity(
                    false,
                    CaptureState::Inactive,
                )),
            ),
            (
                "no automation, pill visible",
                custom(fixtures::blocked_without_uia(true, CaptureState::Active)),
            ),
        ]
    }

    #[test]
    fn skydive_only_is_exactly_the_single_press_without_a_picker() {
        let mut operated = 0;
        let mut refused = 0;
        let mut limits = 0;
        for (name, prepare) in &skydive_screens() {
            for smart in [false, true] {
                let (plain, _) = single_press_outcome(None, smart, prepare.as_ref());
                let (only, phase) =
                    single_press_outcome(Some(ButtonTarget::Skydive), smart, prepare.as_ref());
                assert_eq!(only, plain, "{name}, smart stop {smart}");
                // No picker, no notice: the selector stays out of the way.
                assert_eq!(phase, SelectorPhase::Idle, "{name}");
                assert!(
                    only.feedback.is_some(),
                    "{name}: every press says what happened"
                );
                if only.calls.is_empty() {
                    refused += 1;
                } else {
                    operated += 1;
                }
                limits += usize::from(only.limit_running);
            }
        }
        // The table covers presses that operate Skydive, presses that
        // deliberately do nothing, and a start that this app then owns.
        assert!(
            operated >= 8 && refused >= 4 && limits >= 2,
            "{operated} / {refused} / {limits}"
        );
    }

    #[test]
    fn with_the_picker_skydive_is_exactly_the_single_press_before_and_after_the_choice() {
        let mut direct = Vec::new();
        let mut picked = Vec::new();
        for launch in [Launch::NoShortcut, Launch::NothingAppears, Launch::Appears] {
            for (name, prepare) in &skydive_screens() {
                for smart in [false, true] {
                    let case = format!("{name}, smart stop {smart}, {launch:?}");
                    let both = press_flow(
                        Some(ButtonTarget::Both),
                        smart,
                        launch,
                        1_000,
                        prepare.as_ref(),
                    );
                    // A Skydive that needs the user says so in the same
                    // sentence as without the picker. Otherwise the one
                    // intended difference in what the home screen says:
                    // while Skydive is idle the sentence offers the picker
                    // instead of "starts listening".
                    let same_sentence =
                        |with_picker: &mut PressOutcome, plain: &mut PressOutcome| {
                            if plain.status.attention.is_some() {
                                assert_eq!(
                                    with_picker.status.next_press_ja, plain.status.next_press_ja,
                                    "{case}"
                                );
                            }
                            with_picker.status.next_press_ja.clear();
                            plain.status.next_press_ja.clear();
                        };
                    let Some(mut chosen) = both.chosen else {
                        // Skydive listens, works, holds the microphone or
                        // is between two states: the press is its ordinary
                        // single press, read once and counted once, with no
                        // picker and nothing on screen.
                        let mut first = both.first;
                        let mut plain =
                            press_flow(None, smart, launch, 1_000, prepare.as_ref()).first;
                        assert_eq!(both.first_phase, SelectorPhase::Idle, "{case}");
                        same_sentence(&mut first, &mut plain);
                        assert_eq!(first, plain, "{case}");
                        // Such a press stops Skydive or does nothing. With
                        // the picker, Skydive is never started or launched
                        // without being chosen.
                        assert!(
                            !plain.calls.contains(&"start") && plain.launches.is_empty(),
                            "{case}: {:?}",
                            plain.calls
                        );
                        direct.push((*name, smart, plain.calls.clone()));
                        continue;
                    };
                    // Otherwise the first press only opens the picker.
                    // Skydive is not touched and nothing is launched.
                    assert!(
                        matches!(
                            both.first_phase,
                            SelectorPhase::Selecting { preview: false, .. }
                        ),
                        "{case}: {:?}",
                        both.first_phase
                    );
                    assert!(both.first.calls.is_empty(), "{case}");
                    assert!(both.first.launches.is_empty(), "{case}");
                    // Once Skydive is chosen, what happens is the single
                    // press of the original bridge at that moment: the same
                    // controls, the same launch shortcut, the same words,
                    // the same state on the home screen.
                    let mut plain = press_flow(None, smart, launch, 1_301, prepare.as_ref()).first;
                    same_sentence(&mut chosen, &mut plain);
                    // The other intended differences: two presses were
                    // counted, and Skydive was also read when the picker
                    // opened.
                    for outcome in [&mut plain, &mut chosen] {
                        outcome.presses = 0;
                        outcome.screen_reads = 0;
                    }
                    assert_eq!(chosen, plain, "{case}");
                    picked.push((*name, launch, plain.calls.clone(), plain.launches.clone()));
                }
            }
        }
        let went_direct = |name: &str, smart: bool| {
            direct
                .iter()
                .find(|(screen, on, _)| *screen == name && *on == smart)
                .map(|(_, _, calls)| calls.clone())
        };
        // The stops the original bridge makes, by name.
        assert_eq!(went_direct("listening", false), Some(vec!["stop"]));
        assert_eq!(went_direct("listening", true), Some(vec!["stop"]));
        assert_eq!(went_direct("task running", true), Some(vec!["stop_task"]));
        assert_eq!(
            went_direct("task with a title", true),
            Some(vec!["stop_task"])
        );
        assert_eq!(
            went_direct("composer work", true),
            Some(vec!["stop_composer"])
        );
        // A task that holds the microphone is left alone when the smart
        // stop is off, with the reason, as without the picker.
        assert_eq!(went_direct("task running", false), Some(vec![]));
        let chose = |name: &str, launch: Launch| {
            picked
                .iter()
                .find(|(screen, how, _, _)| *screen == name && *how == launch)
                .map(|(_, _, calls, launches)| (calls.clone(), launches.clone()))
        };
        // Skydive on screen and idle: the microphone button, no shortcut.
        assert_eq!(
            chose("idle", Launch::Appears),
            Some((vec!["start"], vec![]))
        );
        // Not on screen: the launch shortcut is sent, and listening starts
        // once Skydive is there.
        let shortcut = vec!["Ctrl+Shift+Space".to_string()];
        assert_eq!(
            chose("not running", Launch::Appears),
            Some((vec!["start"], shortcut.clone()))
        );
        assert_eq!(
            chose("not running", Launch::NothingAppears),
            Some((vec![], shortcut))
        );
        // Without a launch shortcut nothing is sent.
        assert_eq!(
            chose("not running", Launch::NoShortcut),
            Some((vec![], vec![]))
        );
    }

    #[test]
    fn a_dots_session_ended_in_chatgpt_never_takes_the_stop_away_from_skydive() {
        use crate::dots::DotsButton;
        use smb_skydive::uia::fixtures;
        type Screen = fn(&MockUi);
        let screens: [(&str, Screen, &str); 3] = [
            (
                "composer work",
                |ui| ui.set_custom(Some(fixtures::composer_work_starting())),
                "stop_composer",
            ),
            (
                "task running",
                |ui| ui.set_state(UiState::TaskRunning),
                "stop_task",
            ),
            ("listening", |ui| ui.set_state(UiState::Listening), "stop"),
        ];
        {
            let target = ButtonTarget::Both;
            for (name, prepare, expected) in screens {
                let dir = TempDir::new("dots-ended-elsewhere");
                let ui = MockUi::idle();
                // Dot is started through the picker.
                let (mut worker, dots) = target_fixture(&dir, &ui, target);
                worker.handle_command(RuntimeCommand::SetSmartSinglePress(true));
                let started = start_dots_with_the_button(&mut worker, target, 1_000);
                assert!(matches!(
                    worker.snapshot().selector.phase,
                    SelectorPhase::DotsListening { .. }
                ));
                // The user sends the dictation inside ChatGPT. This app is
                // not told, and Skydive is then given something to do.
                dots.lock().unwrap().dictating = false;
                prepare(&ui);

                selector_press(&mut worker, started + 20_000);
                assert_eq!(ui.calls(), vec![expected], "{target:?}, {name}");
                // Nothing was pressed or typed in ChatGPT for this press.
                assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);
                let snapshot = worker.snapshot();
                assert_eq!(snapshot.selector.phase, SelectorPhase::Idle);
                assert_eq!(
                    snapshot.last_feedback.map(|feedback| feedback.kind),
                    Some(smb_core::status::FeedbackKind::Done),
                    "{target:?}, {name}"
                );
            }
        }
    }

    #[test]
    fn from_another_chat_the_dot_is_opened_first_and_dictation_waits_for_its_screen() {
        use crate::dots::{DotRoute, DotsButton};
        for (sidebar, route) in [(true, DotRoute::Sidebar), (false, DotRoute::Shortcut)] {
            for target in [ButtonTarget::Dots, ButtonTarget::Both] {
                let dir = TempDir::new("dot-opened-first");
                let ui = MockUi::idle();
                let (mut worker, dots) = target_fixture(&dir, &ui, target);
                {
                    let mut trace = dots.lock().unwrap();
                    trace.other_chat = true;
                    trace.sidebar = sidebar;
                }
                let at = start_dots_with_the_button(&mut worker, target, 1_000);
                // ChatGPT was asked once to show the dot. Nothing is dictated
                // into the chat that was open.
                assert!(matches!(
                    worker.snapshot().selector.phase,
                    SelectorPhase::DotsOpening { .. }
                ));
                assert_eq!(dots.lock().unwrap().routes, [route]);
                assert!(dots.lock().unwrap().actions.is_empty());
                // The dot's screen is read back at the next look: dictate.
                worker.tick_at(at + 80);
                assert!(matches!(
                    worker.snapshot().selector.phase,
                    SelectorPhase::DotsListening { .. }
                ));
                let trace = dots.lock().unwrap();
                assert_eq!(trace.actions, [DotsButton::Dictate]);
                assert_eq!(trace.routes, [route]);
                assert_eq!(trace.opened, 1);
                assert!(ui.calls().is_empty());
            }
        }
    }

    #[test]
    fn a_dot_that_does_not_open_is_never_dictated_to_even_when_it_appears_late() {
        use crate::dots::DotRoute;
        for sidebar in [true, false] {
            let dir = TempDir::new("dot-not-opened");
            let ui = MockUi::idle();
            let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
            {
                let mut trace = dots.lock().unwrap();
                trace.other_chat = true;
                trace.sidebar = sidebar;
                trace.stuck = true;
            }
            selector_press(&mut worker, 1_000);
            for at in (1_080..3_700).step_by(80) {
                worker.tick_at(at);
            }
            // Fail closed: a notice, and no recording anywhere.
            assert_eq!(notice(&worker), Some(Notice::DotNotOpened));
            {
                let trace = dots.lock().unwrap();
                assert!(trace.actions.is_empty());
                // Each way of opening the dot is used once at most.
                assert_eq!(
                    trace.routes,
                    if sidebar {
                        vec![DotRoute::Sidebar, DotRoute::Shortcut]
                    } else {
                        vec![DotRoute::Shortcut]
                    }
                );
            }
            let feedback = worker.last_feedback.clone().unwrap();
            assert!(
                format!("{feedback:?}").contains("Dot を開けませんでした"),
                "{feedback:?}"
            );
            // The dot shows up after all. Nobody is waiting for it any more.
            dots.lock().unwrap().other_chat = false;
            for at in (3_700..9_000).step_by(80) {
                worker.tick_at(at);
            }
            assert!(dots.lock().unwrap().actions.is_empty());
            assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        }
    }

    #[test]
    fn a_press_or_a_switch_off_while_the_dot_opens_means_nothing_is_dictated_later() {
        for by_press in [true, false] {
            let dir = TempDir::new("dot-opening-cancelled");
            let ui = MockUi::idle();
            let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
            {
                let mut trace = dots.lock().unwrap();
                trace.other_chat = true;
                trace.stuck = true;
            }
            selector_press(&mut worker, 1_000);
            worker.tick_at(1_080);
            // A bounce of the button right after the first press is ignored.
            selector_press(&mut worker, 1_100);
            assert!(matches!(
                worker.snapshot().selector.phase,
                SelectorPhase::DotsOpening { .. }
            ));
            if by_press {
                selector_press(&mut worker, 1_400);
                assert_eq!(notice(&worker), Some(Notice::Cancelled));
            } else {
                worker.handle_command(RuntimeCommand::SetReceiverButtonControl(false));
                assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
            }
            // The dot arrives late.
            dots.lock().unwrap().other_chat = false;
            for at in (1_480..6_000).step_by(80) {
                worker.tick_at(at);
            }
            assert!(dots.lock().unwrap().actions.is_empty(), "{by_press}");
        }
    }

    #[test]
    fn on_the_dot_the_second_press_sends_with_one_invoke_of_the_plain_send_button() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("dot-plain-send");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
        {
            let mut trace = dots.lock().unwrap();
            trace.plain_send = true;
            trace.sidebar = true;
        }
        selector_press(&mut worker, 1_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsListening { .. }
        ));
        // Already on the dot: nothing was opened.
        assert!(dots.lock().unwrap().routes.is_empty());
        selector_press(&mut worker, 21_000);
        assert_eq!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsSubmitted {
                until_ms: 21_000 + crate::selector::COMPLETION_MS,
                submitted: true,
            }
        );
        for at in (21_080..30_000).step_by(80) {
            worker.tick_at(at);
        }
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::Send]
        );
    }

    #[test]
    fn the_second_press_sends_nothing_once_another_chat_is_shown() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("dot-left");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
        selector_press(&mut worker, 1_000);
        // The user opens another chat; the recording goes on there.
        dots.lock().unwrap().other_chat = true;
        selector_press(&mut worker, 21_000);
        assert_eq!(notice(&worker), Some(Notice::DotsNotSent));
        for at in (21_080..30_000).step_by(80) {
            worker.tick_at(at);
        }
        // Stopped, and nothing that sends was touched.
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::Stop]
        );
        assert!(dots.lock().unwrap().routes.is_empty());
    }

    #[test]
    fn a_dry_run_of_dots_goes_nowhere_in_chatgpt() {
        let dir = TempDir::new("dot-dry-run");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
        dots.lock().unwrap().other_chat = true;
        worker.handle_command(RuntimeCommand::SetDryRun(true));
        selector_press(&mut worker, 1_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsListening { .. }
        ));
        selector_press(&mut worker, 21_000);
        let trace = dots.lock().unwrap();
        assert_eq!(trace.opened, 0);
        assert!(trace.routes.is_empty() && trace.actions.is_empty());
    }

    #[test]
    fn a_press_that_finds_dots_already_ended_starts_nothing() {
        use crate::dots::DotsButton;
        for (target, skydive_listening) in [
            (ButtonTarget::Both, false),
            (ButtonTarget::Dots, false),
            // Dot only never operates Skydive, also here.
            (ButtonTarget::Dots, true),
        ] {
            let dir = TempDir::new("dots-ended-idle");
            let ui = MockUi::idle();
            let (mut worker, dots) = target_fixture(&dir, &ui, target);
            let started = start_dots_with_the_button(&mut worker, target, 1_000);
            dots.lock().unwrap().dictating = false;
            if skydive_listening {
                ui.set_state(UiState::Listening);
            }

            selector_press(&mut worker, started + 20_000);
            assert_eq!(notice(&worker), Some(Notice::DotsEnded), "{target:?}");
            // No new dictation, nothing sent, Skydive untouched.
            assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);
            assert!(ui.calls().is_empty(), "{target:?}");

            // The next press is an ordinary first press again.
            ui.set_state(UiState::Idle);
            worker.tick_at(started + 25_000);
            selector_press(&mut worker, started + 26_000);
            if target == ButtonTarget::Both {
                assert!(matches!(
                    worker.snapshot().selector.phase,
                    SelectorPhase::Selecting { .. }
                ));
            } else {
                assert_eq!(dots.lock().unwrap().actions.len(), 2);
            }
        }

        // While dictation is still on, or when ChatGPT cannot be read, the
        // press ends Dot exactly as before.
        let dir = TempDir::new("dots-still-on");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        let started = start_dots_with_the_button(&mut worker, ButtonTarget::Both, 1_000);
        ui.set_state(UiState::TaskRunning);
        worker.handle_command(RuntimeCommand::SetSmartSinglePress(true));
        selector_press(&mut worker, started + 20_000);
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::FinishAndSend]
        );
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn a_notice_on_screen_never_delays_the_skydive_stop() {
        let dir = TempDir::new("notice-then-stop");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        worker.handle_command(RuntimeCommand::SetSmartSinglePress(true));
        // A press while Skydive holds the microphone unseen: no picker and
        // no notice. The press goes to Skydive, which cannot be read, so
        // nothing is operated and the home screen says why.
        ui.set_uipi_blocked();
        selector_press(&mut worker, 1_000);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert!(ui.calls().is_empty());
        let feedback = worker.snapshot().last_feedback.expect("says why");
        assert_eq!(
            feedback.kind,
            smb_core::status::FeedbackKind::NothingDone,
            "{feedback:?}"
        );
        // Skydive becomes readable and is working from the composer: the
        // very next press stops it.
        ui.inner.lock().unwrap().uipi_blocked = false;
        ui.set_custom(Some(smb_skydive::uia::fixtures::composer_work_starting()));
        selector_press(&mut worker, 1_300);
        assert_eq!(ui.calls(), vec!["stop_composer"]);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert!(dots.lock().unwrap().actions.is_empty());
    }

    /// The task pill is on screen without its Stop, and the composer has
    /// none either: Skydive is changing from one state to the next.
    fn pill_without_a_stop() -> smb_skydive::UiSnapshot {
        let mut snapshot = smb_skydive::uia::fixtures::task_running("Report");
        for window in &mut snapshot.windows {
            window
                .elements
                .retain(|element| element.automation_id.as_deref() != Some("Stop"));
        }
        snapshot
    }

    #[test]
    fn a_press_that_cannot_read_skydive_mid_change_leaves_the_retry_free_to_stop_it() {
        use smb_skydive::uia::fixtures;
        type Next = (&'static str, fn() -> smb_skydive::UiSnapshot, &'static str);
        let next: [Next; 3] = [
            (
                "working, composer Stop",
                fixtures::composer_work_starting,
                "stop_composer",
            ),
            (
                "working, pill Stop",
                || fixtures::task_running("Report"),
                "stop_task",
            ),
            ("listening", fixtures::listening, "stop"),
        ];
        for (name, screen, stop) in next {
            // What the original bridge does: nothing, then the stop.
            let mut expected = Vec::new();
            for target in [None, Some(ButtonTarget::Skydive), Some(ButtonTarget::Both)] {
                let name = format!("{name}, {target:?}");
                let dir = TempDir::new("mid-change-retry");
                let ui = MockUi::idle();
                let mut config = target_config(target.unwrap_or_default());
                config.smart_single_press = true;
                let (mut worker, dots) = if target.is_some() {
                    selector_fixture(&dir, &ui, config)
                } else {
                    let mut worker =
                        worker_with(ui.clone(), MockSender::new(), config, dir.config_path());
                    worker
                        .engine_mut()
                        .adapter_mut()
                        .connect_receiver(MOBILE_RX, None);
                    worker.tick_at(1);
                    (worker, Arc::new(Mutex::new(DotsTrace::default())))
                };
                ui.set_custom(Some(pill_without_a_stop()));
                assert_eq!(
                    worker.engine().target().observe_report().state,
                    SkydiveState::Unknown,
                    "{name}"
                );
                selector_press(&mut worker, 1_000);
                assert!(ui.calls().is_empty(), "{name}");
                // No picker (it would swallow the retry) and no notice:
                // nothing is put on screen for Skydive.
                assert_eq!(
                    worker.snapshot().selector.phase,
                    SelectorPhase::Idle,
                    "{name}"
                );
                // The user presses again a moment later.
                ui.set_custom(Some(screen()));
                selector_press(&mut worker, 1_400);
                assert_eq!(ui.calls(), vec![stop], "{name}");
                assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
                let trace = dots.lock().unwrap();
                assert_eq!(trace.opened, 0, "{name}");
                assert!(trace.actions.is_empty(), "{name}");
                if target.is_none() {
                    expected = ui.calls();
                } else {
                    assert_eq!(ui.calls(), expected, "{name}");
                }
            }
        }
    }

    #[test]
    fn dots_only_starts_nothing_while_skydive_is_mid_change() {
        let dir = TempDir::new("dots-only-mid-change");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
        ui.set_custom(Some(pill_without_a_stop()));
        selector_press(&mut worker, 1_000);
        assert_eq!(notice(&worker), Some(Notice::SkydiveBusy));
        assert!(ui.calls().is_empty());
        assert!(dots.lock().unwrap().actions.is_empty());
        // Unreadable because Windows hides Skydive is different: that lasts,
        // and the picker (and so Dot) must stay reachable.
        let (mut worker, _dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        ui.set_custom(Some(smb_skydive::uia::fixtures::blocked_by_integrity(
            true,
            smb_skydive::CaptureState::Inactive,
        )));
        selector_press(&mut worker, 1_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::Selecting { .. }
        ));
    }

    #[test]
    fn a_running_task_shows_its_stop_button_whatever_the_button_controls() {
        use smb_core::i18n::{with_language, Language};
        let mut models = serde_json::Map::new();
        for language in [Language::Ja, Language::En] {
            for target in [
                ButtonTarget::Both,
                ButtonTarget::Skydive,
                ButtonTarget::Dots,
            ] {
                for smart in [true, false] {
                    let dir = TempDir::new("task-running-page");
                    let ui = MockUi::idle();
                    let (mut worker, _dots) = target_fixture(&dir, &ui, target);
                    worker.handle_command(RuntimeCommand::SetSmartSinglePress(smart));
                    ui.set_state(UiState::TaskRunning);
                    worker.refresh_skydive_now();
                    let snapshot = worker.snapshot();
                    let model: serde_json::Value = with_language(language, || {
                        // The sentences are built when the snapshot is.
                        let snapshot = worker.snapshot();
                        serde_json::from_str(
                            &crate::bridge::UiModel::from_snapshot(&snapshot).to_json(),
                        )
                        .unwrap()
                    });
                    let name = format!("{target:?}, smart stop {smart}");
                    // The Skydive row: "Working" with the Stop button.
                    assert_eq!(model["skydive"]["key"], "task_running", "{name}");
                    assert_eq!(model["skydive"]["active"], true, "{name}");
                    assert_eq!(model["settings"]["smart_press"], smart, "{name}");
                    if target == ButtonTarget::Dots {
                        // The button does not operate Skydive in this mode;
                        // the card says what it does instead.
                        assert_ne!(model["status"]["key"], "task_running", "{name}");
                    } else {
                        // The purple "Skydive is working" card.
                        assert_eq!(model["status"]["key"], "task_running", "{name}");
                        assert_eq!(
                            snapshot.status.next_press == smb_core::status::NextPress::StopTask,
                            smart,
                            "{name}"
                        );
                    }
                    // The Stop button on the page stops the task in every mode.
                    worker.handle_command(RuntimeCommand::StopSkydiveTask);
                    assert_eq!(ui.calls(), vec!["stop_task"], "{name}");
                    let key = format!(
                        "task_{}_{}-{}",
                        format!("{target:?}").to_lowercase(),
                        if smart { "smart" } else { "plain" },
                        language.tag()
                    );
                    models.insert(
                        key,
                        serde_json::json!({ "lang": language.tag(), "tab": "dashboard", "model": model }),
                    );
                }
            }
        }
        // For the layout check: `SMB_TASK_MODEL_OUT=<file>`.
        if let Ok(out) = std::env::var("SMB_TASK_MODEL_OUT") {
            std::fs::write(out, serde_json::Value::Object(models).to_string()).unwrap();
        }
    }

    #[test]
    fn skydive_only_starts_and_stops_with_one_press_each() {
        let dir = TempDir::new("skydive-only");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Skydive);

        selector_press(&mut worker, 1_000);
        assert_eq!(ui.calls(), vec!["start"]);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        selector_press(&mut worker, 5_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);

        // A task is stopped with one press only when the smart stop is on.
        ui.set_state(UiState::TaskRunning);
        worker.handle_command(RuntimeCommand::SetSmartSinglePress(false));
        selector_press(&mut worker, 9_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        worker.handle_command(RuntimeCommand::SetSmartSinglePress(true));
        selector_press(&mut worker, 12_000);
        assert_eq!(ui.calls(), vec!["start", "stop", "stop_task"]);

        // The preview has nothing to show in this mode.
        worker.handle_command(RuntimeCommand::PreviewSelector);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        let trace = dots.lock().unwrap();
        assert_eq!((trace.opened, trace.control_reads), (0, 0));
        assert!(trace.actions.is_empty());
    }

    #[test]
    fn dots_only_starts_and_sends_with_one_press_each_and_never_operates_skydive() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("dots-only");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);

        selector_press(&mut worker, 1_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsListening { .. }
        ));
        assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);
        assert_eq!(dots.lock().unwrap().opened, 1);

        // After the cancel window the next press finishes and sends.
        selector_press(&mut worker, 1_000 + 1_500);
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::FinishAndSend]
        );
        worker.tick_at(9_000);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);

        // Skydive working on a task with the microphone still open: nothing
        // starts, and the task is left alone even with the smart stop on.
        worker.handle_command(RuntimeCommand::SetSmartSinglePress(true));
        ui.set_state(UiState::TaskRunning);
        selector_press(&mut worker, 10_000);
        assert_eq!(notice(&worker), Some(Notice::MicBusy));
        assert_eq!(dots.lock().unwrap().actions.len(), 2);
        assert!(ui.calls().is_empty());

        // The same task with the microphone released: Dot starts, and the
        // task is still not stopped.
        ui.set_custom(Some(smb_skydive::uia::fixtures::task_running("Report")));
        selector_press(&mut worker, 14_000);
        assert_eq!(dots.lock().unwrap().actions.len(), 3);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsListening { .. }
        ));
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn dots_only_starts_nothing_while_skydive_listens_or_without_chatgpt() {
        type Prepare = fn(&MockUi);
        let listening: [(&str, Prepare); 3] = [
            ("listening", |ui| ui.set_state(UiState::Listening)),
            ("composer listening", |ui| {
                ui.set_state(UiState::ComposerListening)
            }),
            ("microphone held unseen", |ui| ui.set_uipi_blocked()),
        ];
        for (name, prepare) in listening {
            let dir = TempDir::new("dots-only-mic-busy");
            let ui = MockUi::idle();
            let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
            prepare(&ui);

            selector_press(&mut worker, 1_000);
            assert_eq!(notice(&worker), Some(Notice::MicBusy), "{name}");
            // The notice is not a picker: a second press does not choose.
            selector_press(&mut worker, 1_400);
            assert_eq!(notice(&worker), Some(Notice::MicBusy), "{name}");
            worker.tick_at(9_000);
            assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
            // Skydive keeps listening: this mode never stops it.
            assert!(ui.calls().is_empty(), "{name}");
            let trace = dots.lock().unwrap();
            assert_eq!(trace.opened, 0, "{name}");
            assert!(trace.actions.is_empty(), "{name}");
        }

        let dir = TempDir::new("dots-only-no-chatgpt");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Dots);
        dots.lock().unwrap().no_window = true;
        selector_press(&mut worker, 1_000);
        assert_eq!(notice(&worker), Some(Notice::DotsUnavailable));
        assert!(ui.calls().is_empty());
        assert_eq!(dots.lock().unwrap().opened, 0);
        // Once ChatGPT is open the same press starts Dot.
        dots.lock().unwrap().no_window = false;
        selector_press(&mut worker, 2_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsListening { .. }
        ));
    }

    #[test]
    fn each_change_to_the_on_screen_prompt_is_saved_and_none_undoes_another() {
        use crate::selector::Choice;
        use smb_core::config::{OverlaySettings, OverlayStyle, Rgb};
        let dir = TempDir::new("overlay-settings");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        let default = OverlaySettings::default();
        assert_eq!(worker.snapshot().overlay, default);
        let saves = |worker: &TestWorker| {
            worker
                .snapshot()
                .log
                .iter()
                .filter(|entry| entry.message.contains("画面の案内"))
                .count()
        };

        let mut expected = default;
        for (change, apply) in [
            (
                OverlayChange::Style(OverlayStyle::IconsVertical),
                (|o: &mut OverlaySettings| o.style = OverlayStyle::IconsVertical)
                    as fn(&mut OverlaySettings),
            ),
            (
                OverlayChange::Place {
                    x: 10_000,
                    y: 5_000,
                },
                |o| (o.x, o.y) = (10_000, 5_000),
            ),
            (
                OverlayChange::Color(Choice::Skydive, Rgb(255, 136, 0)),
                |o| o.skydive_color = Rgb(255, 136, 0),
            ),
            (OverlayChange::Color(Choice::Dots, Rgb(170, 90, 255)), |o| {
                o.dots_color = Rgb(170, 90, 255)
            }),
        ] {
            worker.handle_command(RuntimeCommand::UpdateOverlay(change));
            apply(&mut expected);
            assert_eq!(worker.snapshot().overlay, expected, "{change:?}");
            assert_eq!(saved_config(&dir).overlay, expected, "{change:?}");
        }
        assert_eq!(saves(&worker), 4);
        // The same value again writes nothing.
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::Style(
            OverlayStyle::IconsVertical,
        )));
        assert_eq!(saves(&worker), 4);
        // A place past the end of the screen is brought back onto it.
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::Place {
            x: u16::MAX,
            y: 20_000,
        }));
        (expected.x, expected.y) = (10_000, 10_000);
        assert_eq!(saved_config(&dir).overlay, expected);
        // The size the wheel gave it is saved like the place, the same size
        // again writes nothing, and one out of range is brought into it.
        let before = saves(&worker);
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::Scale(135)));
        expected.scale_pct = 135;
        assert_eq!(worker.snapshot().overlay, expected);
        assert_eq!(saved_config(&dir).overlay, expected);
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::Scale(135)));
        assert_eq!(saves(&worker), before + 1);
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::Scale(
            u16::MAX,
        )));
        assert_eq!(saved_config(&dir).overlay.scale_pct, 200);
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::Scale(0)));
        assert_eq!(saved_config(&dir).overlay.scale_pct, 70);
        expected.scale_pct = 70;
        assert_eq!((expected.x, expected.y), (10_000, 10_000));
        assert_eq!(saved_config(&dir).overlay, expected);

        // Saving the selector settings (a whole object from the page) and
        // the language leaves the prompt where and how it was.
        let mut settings = worker.snapshot().selector_settings.clone();
        settings.target = ButtonTarget::Dots;
        worker.handle_command(RuntimeCommand::SetSelectorSettings(settings));
        worker.handle_command(RuntimeCommand::SetLanguage(
            smb_core::i18n::LanguageSetting::En,
        ));
        assert_eq!(saved_config(&dir).overlay, expected);
        assert_eq!(saved_config(&dir).selector.target, ButtonTarget::Dots);

        // Each reset touches only its own half: the place with the size, or
        // the colours.
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::ResetPlace));
        (expected.x, expected.y) = (default.x, default.y);
        expected.scale_pct = 100;
        assert_eq!(saved_config(&dir).overlay, expected);
        worker.handle_command(RuntimeCommand::UpdateOverlay(OverlayChange::ResetColors));
        expected.skydive_color = default.skydive_color;
        expected.dots_color = default.dots_color;
        assert_eq!(saved_config(&dir).overlay, expected);
        assert_eq!(expected.style, OverlayStyle::IconsVertical);

        // None of this presses, opens or sends anything.
        assert!(ui.calls().is_empty());
        let trace = dots.lock().unwrap();
        assert!(trace.actions.is_empty());
        assert_eq!(trace.opened, 0);
    }

    #[test]
    fn changing_what_the_button_controls_closes_the_picker_and_keeps_a_dots_session() {
        use crate::dots::DotsButton;
        let dir = TempDir::new("target-change");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        let retarget = |worker: &mut TestWorker, target: ButtonTarget| {
            let mut settings = worker.snapshot().selector_settings.clone();
            settings.target = target;
            worker.handle_command(RuntimeCommand::SetSelectorSettings(settings));
        };

        selector_press(&mut worker, 1_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::Selecting { .. }
        ));
        retarget(&mut worker, ButtonTarget::Dots);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert_eq!(saved_config(&dir).selector.target, ButtonTarget::Dots);
        assert!(ui.calls().is_empty());
        assert!(dots.lock().unwrap().actions.is_empty());

        // The very next press follows the new setting: Dot, no picker.
        selector_press(&mut worker, 1_300);
        assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);

        // Switching to the picker while Dot records leaves the recording
        // alone, and the button still ends it.
        retarget(&mut worker, ButtonTarget::Both);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::DotsListening { .. }
        ));
        selector_press(&mut worker, 1_300 + 1_500);
        assert_eq!(
            dots.lock().unwrap().actions,
            [DotsButton::Dictate, DotsButton::FinishAndSend]
        );
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn switching_to_skydive_only_ends_everything_of_the_selector_and_sends_nothing() {
        use crate::dots::DotsButton;
        let retarget = |worker: &mut TestWorker, target: ButtonTarget| {
            let mut settings = worker.snapshot().selector_settings.clone();
            settings.target = target;
            worker.handle_command(RuntimeCommand::SetSelectorSettings(settings));
        };
        // While Dot records: the dictation is stopped and nothing is sent.
        // Nothing may go on that the user would no longer see.
        for from in [ButtonTarget::Both, ButtonTarget::Dots] {
            let dir = TempDir::new("to-skydive-only");
            let ui = MockUi::idle();
            let (mut worker, dots) = target_fixture(&dir, &ui, from);
            start_dots_with_the_button(&mut worker, from, 1_000);
            assert!(matches!(
                worker.snapshot().selector.phase,
                SelectorPhase::DotsListening { .. }
            ));
            retarget(&mut worker, ButtonTarget::Skydive);
            assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
            assert_eq!(
                dots.lock().unwrap().actions,
                [DotsButton::Dictate, DotsButton::Stop],
                "{from:?}"
            );
            assert!(ui.calls().is_empty());
            // From here on the button is the Skydive single press.
            selector_press(&mut worker, 10_000);
            assert_eq!(ui.calls(), vec!["start"], "{from:?}");
            selector_press(&mut worker, 14_000);
            assert_eq!(ui.calls(), vec!["start", "stop"], "{from:?}");
            assert_eq!(dots.lock().unwrap().actions.len(), 2, "{from:?}");
        }

        // An open picker and a notice are closed as well.
        let dir = TempDir::new("to-skydive-only-picker");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        selector_press(&mut worker, 1_000);
        assert!(matches!(
            worker.snapshot().selector.phase,
            SelectorPhase::Selecting { .. }
        ));
        retarget(&mut worker, ButtonTarget::Skydive);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        retarget(&mut worker, ButtonTarget::Dots);
        dots.lock().unwrap().no_window = true;
        worker.tick_at(8_000);
        selector_press(&mut worker, 9_000);
        assert_eq!(notice(&worker), Some(Notice::DotsUnavailable));
        retarget(&mut worker, ButtonTarget::Skydive);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        assert!(ui.calls().is_empty());
        assert!(dots.lock().unwrap().actions.is_empty());
    }

    #[test]
    fn skydive_only_never_shows_anything_whatever_skydive_is_doing() {
        // Every press, on every Skydive screen, leaves the selector idle:
        // no picker, no status and no notice exists to be shown.
        for (name, prepare) in &skydive_screens() {
            for smart in [false, true] {
                let dir = TempDir::new("skydive-only-silent");
                let ui = MockUi::idle();
                let mut config = target_config(ButtonTarget::Skydive);
                config.smart_single_press = smart;
                let (mut worker, dots) = selector_fixture(&dir, &ui, config);
                prepare(&ui);
                for at in [1_000, 1_100, 1_400, 3_000, 9_000] {
                    selector_press(&mut worker, at);
                    assert_eq!(
                        worker.snapshot().selector.phase,
                        SelectorPhase::Idle,
                        "{name}, smart stop {smart}, at {at}"
                    );
                    worker.handle_command(RuntimeCommand::PreviewSelector);
                    assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
                }
                let trace = dots.lock().unwrap();
                assert_eq!((trace.opened, trace.control_reads), (0, 0), "{name}");
                assert!(trace.actions.is_empty(), "{name}");
            }
        }
    }

    #[test]
    fn a_press_right_after_dots_starts_cancels_it_without_sending() {
        use crate::dots::DotsButton;
        for target in [ButtonTarget::Both, ButtonTarget::Dots] {
            for cancel_button in [true, false] {
                let dir = TempDir::new("dots-undo");
                let ui = MockUi::idle();
                let (mut worker, dots) = target_fixture(&dir, &ui, target);
                dots.lock().unwrap().cancel_button = cancel_button;

                let started = start_dots_with_the_button(&mut worker, target, 1_000);
                selector_press(&mut worker, started + 600);
                // ChatGPT's own "cancel" throws the recording away. Without it
                // the fallback is "stop", which never sends either.
                let (button, expected) = if cancel_button {
                    (DotsButton::Cancel, Notice::DotsDiscarded)
                } else {
                    (DotsButton::Stop, Notice::DotsStoppedTextKept)
                };
                assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate, button]);
                assert_eq!(notice(&worker), Some(expected));
                worker.tick_at(10_000);
                assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
                assert_eq!(dots.lock().unwrap().actions.len(), 2);
                assert!(ui.calls().is_empty());
            }
        }
    }

    #[test]
    fn a_press_while_dots_is_still_starting_cancels_as_soon_as_it_can() {
        use crate::dots::DotsButton;
        for target in [ButtonTarget::Both, ButtonTarget::Dots] {
            let dir = TempDir::new("dots-undo-starting");
            let ui = MockUi::idle();
            let (mut worker, dots) = target_fixture(&dir, &ui, target);
            {
                let mut trace = dots.lock().unwrap();
                trace.never_starts = true;
                trace.cancel_button = true;
            }
            let started = start_dots_with_the_button(&mut worker, target, 1_000);
            assert!(matches!(
                worker.snapshot().selector.phase,
                SelectorPhase::DotsStarting { undo: true, .. }
            ));
            // Nothing to cancel with yet: wait instead of toggling anything.
            selector_press(&mut worker, started + 300);
            assert!(matches!(
                worker.snapshot().selector.phase,
                SelectorPhase::DotsCancelling { .. }
            ));
            assert_eq!(dots.lock().unwrap().actions, [DotsButton::Dictate]);
            // Dictation appears late; it is cancelled at the next check.
            dots.lock().unwrap().dictating = true;
            worker.tick_at(started + 500);
            assert_eq!(
                dots.lock().unwrap().actions,
                [DotsButton::Dictate, DotsButton::Cancel]
            );
            assert_eq!(notice(&worker), Some(Notice::DotsDiscarded));

            // Dictation never appears: give up quietly, still without sending.
            worker.tick_at(8_000);
            let started = start_dots_with_the_button(&mut worker, target, 10_000);
            selector_press(&mut worker, started + 300);
            worker.tick_at(started + 300 + 2_499);
            assert!(matches!(
                worker.snapshot().selector.phase,
                SelectorPhase::DotsCancelling { .. }
            ));
            worker.tick_at(started + 300 + 2_600);
            assert_eq!(notice(&worker), Some(Notice::Cancelled));
            assert_eq!(
                dots.lock().unwrap().actions,
                [DotsButton::Dictate, DotsButton::Cancel, DotsButton::Dictate]
            );
            assert!(ui.calls().is_empty());
        }
    }

    #[test]
    fn nothing_starts_while_skydive_holds_the_microphone_unseen() {
        let dir = TempDir::new("picker-mic-busy");
        let ui = MockUi::idle();
        let (mut worker, dots) = target_fixture(&dir, &ui, ButtonTarget::Both);
        ui.set_uipi_blocked();

        // No picker, so nothing can be chosen on top of Skydive, and no
        // notice either: Skydive shows on screen what it is doing.
        selector_press(&mut worker, 1_000);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        selector_press(&mut worker, 1_400);
        assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
        worker.tick_at(9_000);
        assert!(ui.calls().is_empty());
        let trace = dots.lock().unwrap();
        assert_eq!(trace.opened, 0);
        assert!(trace.actions.is_empty());
    }

    #[test]
    fn a_press_on_composer_work_still_stops_it_through_the_composer() {
        for target in [ButtonTarget::Both, ButtonTarget::Skydive] {
            let dir = TempDir::new("composer-stop");
            let ui = MockUi::idle();
            let (mut worker, dots) = target_fixture(&dir, &ui, target);
            worker.handle_command(RuntimeCommand::SetSmartSinglePress(true));
            // Work that started from the composer: the only control is its Stop.
            ui.set_custom(Some(smb_skydive::uia::fixtures::composer_work_starting()));
            let reads = ui.snapshots();

            selector_press(&mut worker, 1_000);
            // The stop is chosen from the screen read for this very press: the
            // composer's own Stop, not the ordinary task stop.
            assert_eq!(ui.calls(), vec!["stop_composer"], "{target:?}");
            assert!(ui.snapshots() > reads);
            assert_eq!(worker.snapshot().selector.phase, SelectorPhase::Idle);
            let trace = dots.lock().unwrap();
            assert_eq!(trace.opened, 0);
            assert!(trace.actions.is_empty());
        }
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

        // TX 個体を観測していない受信機の入力は、受信機単位に帰属する（許可の手順は無い）。
        press_rx_hid(&mut worker, STD_RX, 1_000);
        let snapshot = worker.snapshot();
        assert_eq!(
            (snapshot.press_seq, snapshot.press_tx),
            (1, TxId::receiver_scope(STD_RX))
        );

        worker.handle_command(RuntimeCommand::ReconfirmAndRegister { slot: TxSlot::Tx1 });
        worker.tick();
        assert_eq!(worker.snapshot().press_seq, 1);
        let tx_id = worker.snapshot().tx_cards[0].tx_id.clone();
        assert!(tx_id.is_some());

        // オフにした TX はゲートで拒否される。
        worker.handle_command(RuntimeCommand::SetTxMode {
            slot: TxSlot::Tx1,
            mode: TxMode::Normal,
        });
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
    fn standard_receiver_connection_verifies_short_press_and_is_usable_per_receiver() {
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
        // つないだ時点で受信機単位で使える。手動登録の申し込みは出さない。
        assert!(snapshot.rx_manual_registration_available);
        assert_eq!(
            snapshot.tx_cards[0].identity,
            crate::model::IdentityBadge::ReceiverConsent
        );
        assert!(snapshot.tx_cards[0].can_toggle_mode);
        assert_eq!(snapshot.tx_cards[0].mode, TxMode::Skydive);
        assert!(!snapshot.tx_cards[0].can_reconfirm_register);
        assert!(!snapshot.tx_cards[1].can_reconfirm_register);
        assert!(snapshot.button_control.available);
        assert!(snapshot.button_control.enabled);
    }

    #[test]
    fn mobile_receiver_pid_4011_verifies_short_press_and_fires_from_the_first_press() {
        use smb_core::status::BridgeVisualState;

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

        // 許可の手順は無い。つないだ時点で、オンのまま使える状態になる。
        let snapshot = worker.snapshot();
        assert!(snapshot.button_control.available);
        assert!(snapshot.button_control.enabled);
        assert_eq!(snapshot.status.state, BridgeVisualState::Ready);
        assert!(ui.calls().is_empty());

        // 最初の押下から Skydive を操作できる（モバイル RX でも短押しが発火する）。
        press_rx_hid(&mut worker, MOBILE_RX, 20_000);
        assert_eq!(ui.calls(), vec!["start"]);
        let snapshot = worker.snapshot();
        assert_eq!(snapshot.status.state, BridgeVisualState::Listening);
        // 次の押下で止まる。
        press_rx_hid(&mut worker, MOBILE_RX, 30_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
    }

    #[test]
    fn non_dji_receiver_stays_unverified_and_never_acts() {
        use smb_core::status::{BridgeVisualState, NoActionReason};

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
        // 許可の手順が無くても、下ボタンの動作を確認できていない受信機では
        // 何も操作しない（緑にもならない）。
        assert_ne!(worker.snapshot().status.state, BridgeVisualState::Ready);
        assert!(!worker.engine().skydive_volume_suppression_effective());
        press_rx_hid(&mut worker, OTHER_VENDOR_RX, 1_000);
        assert!(ui.calls().is_empty());
        assert_eq!(
            worker.snapshot().last_feedback.and_then(|f| f.reason),
            Some(NoActionReason::CapabilityUnverified)
        );
        // スイッチをオンにし直しても変わらない。
        worker.handle_command(RuntimeCommand::SetReceiverButtonControl(true));
        press_rx_hid(&mut worker, OTHER_VENDOR_RX, 10_000);
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn other_dji_products_work_per_receiver_from_hid_presses_only() {
        for rx in [
            r"\\?\HID#VID_2CA3&PID_4115&MI_05&COL01#4ch",
            r"\\?\HID#VID_2CA3&PID_4010&MI_01&COL02#another",
        ] {
            let dir = TempDir::new("compatible-rx");
            let ui = MockUi::idle();
            let mut worker = worker_with(
                ui.clone(),
                MockSender::new(),
                enabled_config(),
                dir.config_path(),
            );
            connect_live_rx(&mut worker, rx);
            assert_eq!(
                worker.snapshot().rx.kind,
                crate::model::RxKind::CompatibleDji
            );
            assert!(worker.snapshot().button_control.available);
            assert!(worker.snapshot().button_control.enabled);
            assert_eq!(
                worker.engine().capabilities().lower_short_press,
                SupportState::Verified
            );
            // マイクの手動登録は使わない。
            assert!(worker
                .engine_mut()
                .register_rx_manual_binding(rx, "TX")
                .is_err());

            // HID 以外の経路から来た押下は、この受信機では数えない。
            let fake = lower_short(rx, TxSlot::Tx1, 2_000);
            let events = worker.engine_mut().handle_button(RawButtonEvent {
                tx_slot: None,
                ..fake
            });
            worker.process_events(events);
            worker.tick_at(5_000);
            assert!(ui.calls().is_empty());

            // HID の押下は、最初の 1 回から操作する。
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
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            enabled_config(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, MOBILE_RX);
        assert_eq!(
            worker.engine().capabilities().lower_short_press,
            SupportState::Verified
        );

        // 抜き差しと押下が同じ読み取りに入っても、短押しの確認は引き継がない。
        let adapter = worker.engine_mut().adapter_mut();
        adapter.disconnect_receiver(MOBILE_RX);
        adapter.connect_receiver(OTHER_VENDOR_RX, None);
        press_rx_hid(&mut worker, OTHER_VENDOR_RX, 10_000);
        assert_eq!(worker.engine().sole_receiver(), Some(OTHER_VENDOR_RX));
        assert!(worker.snapshot().button_control.enabled);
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
    fn zero_driver_manual_rx_binding_replaces_the_receiver_card_while_bound() {
        let dir = TempDir::new("rx-manual");
        let ui = MockUi::idle();
        let mut worker = worker_with(
            ui.clone(),
            MockSender::new(),
            AppConfig::default(),
            dir.config_path(),
        );
        connect_live_rx(&mut worker, STD_RX);

        // 登録の前は、受信機単位のカード（最初からオン）。
        assert_eq!(
            worker.snapshot().tx_cards[0].identity,
            crate::model::IdentityBadge::ReceiverConsent
        );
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

        // 手動登録したマイクは、マイクごとのスイッチで決まる（登録した時点でオン）。
        // オフにしている間は押しても何も起きない。
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Skydive);
        worker.handle_command(RuntimeCommand::ToggleTxMode { slot: TxSlot::Tx1 });
        assert_eq!(worker.snapshot().tx_cards[0].mode, TxMode::Normal);
        press_rx_hid(&mut worker, STD_RX, 1_000);
        assert!(ui.calls().is_empty());

        // TX1 をオンに戻す（master 有効・このワーカーは Dry-Run 解除）。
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
            .any(|entry| entry.message.contains("「作業中の1回押しで停止」を OFF")));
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
                enable_selector: false,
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

    // ----- Skydive のプロセスが無いとき: アプリを起動する -----

    /// テスト用のアプリ ID（本物ではない。テストから Skydive が開くことはない）。
    const MOCK_APP_ID: &str = "Mock.Package_0000000000000!Skydive";

    /// アプリの起動を記録するだけのモック。起動した瞬間に `on_launch` を呼ぶ。
    struct MockLauncher {
        opened: Arc<Mutex<usize>>,
        on_launch: Box<dyn FnMut() + Send>,
        /// `Some` の間は起動に失敗する。
        fail: Arc<Mutex<Option<smb_skydive::AppLaunchError>>>,
    }

    impl smb_skydive::SkydiveAppLauncher for MockLauncher {
        fn app_id(&self) -> &str {
            MOCK_APP_ID
        }

        fn launch(&mut self) -> Result<(), smb_skydive::AppLaunchError> {
            *self.opened.lock().unwrap() += 1;
            if let Some(error) = self.fail.lock().unwrap().clone() {
                return Err(error);
            }
            (self.on_launch)();
            Ok(())
        }
    }

    /// 押下を外から積める受信機（起動を待っている間に届いた押下を再現する）。
    #[derive(Clone, Default)]
    struct QueueAdapter {
        queue: Arc<Mutex<Vec<AdapterEvent>>>,
    }

    impl QueueAdapter {
        fn push(&self, event: AdapterEvent) {
            self.queue.lock().unwrap().push(event);
        }
    }

    impl ReceiverAdapter for QueueAdapter {
        type Error = smb_dji::adapter::AdapterError;

        fn drain_events(&mut self) -> Result<Vec<AdapterEvent>, Self::Error> {
            Ok(std::mem::take(&mut *self.queue.lock().unwrap()))
        }

        fn transmit(
            &mut self,
            _frame: &smb_core::safety::AllowlistedCommandFrame,
        ) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    type ColdWorker = RuntimeWorker<
        QueueAdapter,
        SkydiveController<MockUi, MockSender, MockLauncher>,
        FixedProbe,
    >;

    struct Cold {
        worker: ColdWorker,
        adapter: QueueAdapter,
        opened: Arc<Mutex<usize>>,
        sent: Arc<Mutex<Vec<String>>>,
        fail: Arc<Mutex<Option<smb_skydive::AppLaunchError>>>,
        /// 下ボタンの対象（`None` はセレクターなし＝単独アプリと同じ経路）。
        target: Option<ButtonTarget>,
        dots: Arc<Mutex<DotsTrace>>,
        _dir: TempDir,
    }

    impl Cold {
        /// 下ボタンの押下 1 回分（まだ処理しない）。
        fn button(&self, now: u64) -> AdapterEvent {
            AdapterEvent::Button(match self.target {
                None => lower_short("rx-1", TxSlot::Tx1, now),
                Some(_) => RawButtonEvent {
                    rx_instance_id: MOBILE_RX.to_string(),
                    tx_slot: None,
                    button: ButtonKind::LowerLink,
                    action: RawButtonAction::ShortPress,
                    timestamp_ms: now,
                    evidence: EventEvidence::Hid,
                },
            })
        }

        fn press(&mut self, now: u64) {
            self.adapter.push(self.button(now));
            self.worker.tick_at(now);
        }

        /// Skydive を始める操作。2択ビートでは、最初に光る Skydive でもう 1 回押す。
        fn start_skydive(&mut self, now: u64) {
            self.press(now);
            if self.target == Some(ButtonTarget::Both) {
                self.press(now + 300);
                // 選んだ結果（2択を閉じた表示）を出してから、次の周期で開始する。
                self.worker.tick_at(now + 350);
            }
        }

        fn log(&self) -> String {
            self.worker
                .snapshot()
                .log
                .iter()
                .map(|entry| entry.message.clone())
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    /// 起動ショートカット設定済み・アプリ起動つきのワーカー。マイクは確認済みで
    /// Skydive モード（下ボタンがそのまま操作になる）。
    fn cold_worker(ui: &MockUi, on_launch: impl FnMut() + Send + 'static) -> Cold {
        cold_worker_for(None, ui, on_launch)
    }

    /// [`cold_worker`] を、下ボタンの対象（2択ビート／Skydive のみ／Dot のみ）つきで作る。
    /// `None` はセレクターなしで、押下はエンジンがそのまま Skydive の操作にする。
    fn cold_worker_for(
        target: Option<ButtonTarget>,
        ui: &MockUi,
        on_launch: impl FnMut() + Send + 'static,
    ) -> Cold {
        let dir = TempDir::new("cold-launch");
        let opened = Arc::new(Mutex::new(0));
        let fail = Arc::new(Mutex::new(None));
        let launcher = MockLauncher {
            opened: Arc::clone(&opened),
            on_launch: Box::new(on_launch),
            fail: Arc::clone(&fail),
        };
        let (sender, sent) = MockSender::with_on_send(|| {});
        let mut config = match target {
            None => AppConfig::default(),
            Some(target) => target_config(target),
        };
        config.skydive_launch_shortcut = Some("Ctrl+Shift+Space".to_string());
        let controller = SkydiveController::new(ui.clone(), sender, ExecutionMode::Live)
            .with_launch_shortcut(Some(ShortcutSpec::parse("Ctrl+Shift+Space").unwrap()))
            .with_settle_policy(
                smb_skydive::SettlePolicy::new(
                    Duration::from_millis(10),
                    Duration::from_millis(40),
                )
                .with_sleeper(|_| {}),
            )
            .with_app_launcher(launcher);
        let adapter = QueueAdapter::default();
        let mut worker = RuntimeWorker::new(
            adapter.clone(),
            controller,
            FixedProbe::unbound_bulk(),
            Box::new(InMemoryAutoStart::default()),
            WorkerOptions {
                enable_selector: false,
                config,
                config_path: dir.config_path(),
                autostart_enabled: false,
                dry_run: false,
                diagnostic_mode: DiagnosticMode::Normal,
                startup_notice: None,
            },
        );
        let dots = Arc::new(Mutex::new(DotsTrace::default()));
        if target.is_some() {
            // 実際のアプリと同じ構成: 押下はセレクターが受け取る。
            worker.enable_selector(Box::new(SelectorDots(Arc::clone(&dots))));
            adapter.push(AdapterEvent::ReceiverConnected {
                rx_instance_id: MOBILE_RX.to_string(),
                rx_serial: None,
            });
            worker.tick_at(1_000);
            return Cold {
                worker,
                adapter,
                opened,
                sent,
                fail,
                target,
                dots,
                _dir: dir,
            };
        }
        let tx_serial = "TXA00000000001";
        adapter.push(AdapterEvent::ReceiverConnected {
            rx_instance_id: "rx-1".to_string(),
            rx_serial: Some("RX000000000001".to_string()),
        });
        adapter.push(AdapterEvent::TransmitterSnapshot {
            rx_instance_id: "rx-1".to_string(),
            rx_serial: Some("RX000000000001".to_string()),
            observations: vec![observation(
                "rx-1",
                Some("RX000000000001"),
                TxSlot::Tx1,
                Some(tx_serial),
            )],
        });
        let events = worker.engine_mut().poll();
        worker.process_events(events);
        worker
            .engine_mut()
            .set_capability(Capability::LowerShortPress, SupportState::Verified);
        let events = worker.engine_mut().set_master_enabled(true);
        worker.process_events(events);
        let tx_id = TxId::hardware_serial(tx_serial).expect("valid serial");
        let events = worker.engine_mut().set_tx_mode(&tx_id, TxMode::Skydive);
        worker.process_events(events);
        worker.tick_at(1_000);
        Cold {
            worker,
            adapter,
            opened,
            sent,
            fail,
            target,
            dots,
            _dir: dir,
        }
    }

    #[test]
    fn with_no_skydive_process_a_press_opens_the_app_and_starts_listening() {
        use smb_core::status::{BridgeVisualState, FeedbackKind};

        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let appearing = ui.clone();
        let mut cold = cold_worker(&ui, move || appearing.set_state(UiState::Idle));
        assert_eq!(
            cold.worker.snapshot().skydive.state,
            smb_core::target::SkydiveState::NotRunning
        );

        cold.press(2_000);

        // アプリを 1 回だけ起動し、ショートカットは送らず、Mic を 1 回だけ押す。
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert_eq!(ui.calls(), vec!["start"]);
        let snapshot = cold.worker.snapshot();
        assert_eq!(snapshot.status.state, BridgeVisualState::Listening);
        assert_eq!(
            snapshot.last_feedback.as_ref().map(|f| f.kind),
            Some(FeedbackKind::Done)
        );
        // 方式（アプリ起動）と結果が、直近の操作とログの両方で分かる。
        let last = snapshot.skydive.last_result.expect("last result");
        assert_eq!(last.app_launch.as_deref(), Some(MOCK_APP_ID));
        assert_eq!(last.shortcut, None);
        assert_eq!(last.result, TargetResult::Confirmed);
        let summary = last.summary();
        assert!(
            summary.contains(&format!(" / アプリ起動: {MOCK_APP_ID}）"))
                && summary.contains("確認済み"),
            "{summary}"
        );
        assert!(cold.log().contains(&summary));
        // 起動ショートカットのときと同じく、確認した「聞き取り中」を表示に保つ。
        assert!(cold.worker.launch_display_hold.is_some());

        // 次の押下は、ふつうの停止（アプリもショートカットも関係しない）。
        cold.press(9_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn while_skydive_waits_in_the_background_a_press_never_opens_the_app() {
        use smb_skydive::uia::fixtures;

        let ui = MockUi::idle();
        ui.set_custom(Some(fixtures::standby()));
        let mut cold = cold_worker(&ui, || {});
        cold.press(2_000);
        // 裏で待機しているときは、これまでどおり起動ショートカットだけ。
        assert_eq!(*cold.opened.lock().unwrap(), 0);
        assert_eq!(
            *cold.sent.lock().unwrap(),
            vec!["Ctrl+Shift+Space".to_string()]
        );
        let last = cold.worker.snapshot().skydive.last_result.expect("last");
        assert_eq!(last.app_launch, None);
        assert_eq!(last.shortcut.as_deref(), Some("Ctrl+Shift+Space"));
        assert!(!last.summary().contains("アプリ起動"));
    }

    #[test]
    fn dry_run_never_opens_the_app_whatever_is_pressed() {
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let mut cold = cold_worker(&ui, || {});
        cold.worker.handle_command(RuntimeCommand::SetDryRun(true));
        cold.press(2_000);
        cold.press(3_000);
        assert_eq!(*cold.opened.lock().unwrap(), 0);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert!(ui.calls().is_empty());
        let last = cold.worker.snapshot().skydive.last_result.expect("last");
        assert!(last.dry_run);
        assert_eq!(last.app_launch.as_deref(), Some(MOCK_APP_ID));
        assert!(cold.worker.launch_display_hold.is_none());
    }

    #[test]
    fn an_app_that_comes_up_out_of_reach_asks_the_user_to_connect() {
        use smb_core::status::{FeedbackKind, SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA};

        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let appearing = ui.clone();
        // 起動した Skydive は管理者権限で動いていて、画面を読めない。
        let mut cold = cold_worker(&ui, move || appearing.set_uipi_blocked());

        cold.press(2_000);

        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert!(ui.calls().is_empty());
        let snapshot = cold.worker.snapshot();
        assert!(snapshot.skydive_permission_required);
        // 「開始を確認できませんでした」ではなく、次にすることを伝える。
        let feedback = snapshot.last_feedback.expect("feedback");
        assert_eq!(feedback.kind, FeedbackKind::Warning);
        assert_eq!(feedback.message_ja, SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA);
        let last = snapshot.skydive.last_result.expect("last");
        assert_eq!(last.app_launch.as_deref(), Some(MOCK_APP_ID));
        assert!(matches!(last.result, TargetResult::Unconfirmed(_)));

        // もう 1 回押しても、アプリを開き直さない（プロセスはもうある）。
        cold.press(9_000);
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn presses_made_while_the_app_was_starting_do_not_stop_the_new_listening() {
        use smb_core::status::BridgeVisualState;

        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let appearing = ui.clone();
        let queue = Arc::new(Mutex::new(None::<QueueAdapter>));
        let during_launch = Arc::clone(&queue);
        // 何も起きないように見えて、待っている間にもう 2 回押した。
        let mut cold = cold_worker(&ui, move || {
            appearing.set_state(UiState::Idle);
            if let Some(adapter) = during_launch.lock().unwrap().as_ref() {
                adapter.push(AdapterEvent::Button(lower_short(
                    "rx-1",
                    TxSlot::Tx1,
                    2_500,
                )));
                adapter.push(AdapterEvent::Button(lower_short(
                    "rx-1",
                    TxSlot::Tx1,
                    3_000,
                )));
            }
        });
        *queue.lock().unwrap() = Some(cold.adapter.clone());

        cold.press(2_000);
        for now in [2_200, 2_400, 2_600] {
            cold.worker.tick_at(now);
        }

        // 開始の 1 回だけ。待っている間の 2 回は、止める操作にならない。
        assert_eq!(ui.calls(), vec!["start"]);
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert_eq!(
            cold.worker.snapshot().status.state,
            BridgeVisualState::Listening
        );
        assert!(
            cold.log()
                .contains("Skydive の起動を待つ間に押された下ボタン 2 回は実行しませんでした"),
            "{}",
            cold.log()
        );

        // そのあとの押下は、ふつうに効く。
        cold.press(9_000);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
    }

    // --- 「Skydive に接続…」直後の事前起動 ---------------------------------------

    impl Cold {
        /// 「Skydive に接続…」を押し、ワーカーの周期と同じ順（結果を出してから
        /// 事前起動）で処理する。事前起動で何かしたら `true`。
        fn connect(&mut self) -> bool {
            self.worker
                .handle_command(RuntimeCommand::EnableSkydiveHelper);
            self.worker.run_pending_warm_up()
        }
    }

    #[test]
    fn connecting_with_no_skydive_process_opens_the_app_and_starts_no_listening() {
        use smb_core::status::BridgeVisualState;
        use smb_core::target::SkydiveState;

        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let appearing = ui.clone();
        let mut cold = cold_worker(&ui, move || appearing.set_state(UiState::Idle));

        // 接続の結果が先に出る。この時点ではまだ何も起動していない。
        cold.worker
            .handle_command(RuntimeCommand::EnableSkydiveHelper);
        let connected = cold.worker.snapshot();
        assert_eq!(
            connected.skydive_helper.state,
            SkydiveHelperState::Connected
        );
        assert_eq!(connected.skydive.state, SkydiveState::NotRunning);
        assert_eq!(*cold.opened.lock().unwrap(), 0);
        assert_eq!(connected.refocus_seq, 0);

        assert!(cold.worker.run_pending_warm_up());

        // アプリを 1 回だけ起動する。Mic は押さず、ショートカットも送らない。
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert_eq!(ui.calls(), vec!["enable_helper"]);
        let snapshot = cold.worker.snapshot();
        assert_eq!(snapshot.skydive.state, SkydiveState::IdleNotListening);
        assert_ne!(snapshot.status.state, BridgeVisualState::Listening);
        assert_eq!(snapshot.skydive_helper.state, SkydiveHelperState::Connected);
        // 押下の記録（直近の操作）には残さず、表示の保持も掛けない。
        assert!(snapshot.skydive.last_result.is_none());
        assert!(cold.worker.launch_display_hold.is_none());
        assert!(
            cold.log().contains(&format!(
                "あらかじめ起動しました（聞き取りは開始していません / アプリ起動: {MOCK_APP_ID}）"
            )),
            "{}",
            cold.log()
        );
        // 起動を確認できたので、ダッシュボードを前面へ戻す合図を 1 回出す。
        assert_eq!(snapshot.refocus_seq, 1);

        // 同じ接続でもう一度試すことはない。
        assert!(!cold.worker.run_pending_warm_up());
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert_eq!(cold.worker.snapshot().refocus_seq, 1);

        // 最初の押下は、起動を待たずにそのまま開始になる。
        cold.press(2_000);
        assert_eq!(ui.calls(), vec!["enable_helper", "start"]);
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert_eq!(cold.worker.snapshot().refocus_seq, 1);
    }

    #[test]
    fn connecting_while_a_skydive_process_exists_opens_nothing() {
        use smb_skydive::uia::fixtures;

        // 画面に出ている（待機・聞き取り中）ときも、裏で待機しているときも。
        for case in ["idle", "listening", "standby"] {
            let ui = MockUi::idle();
            match case {
                "idle" => {}
                "listening" => ui.set_state(UiState::Listening),
                _ => ui.set_custom(Some(fixtures::standby())),
            }
            let mut cold = cold_worker(&ui, || {});
            let log_before = cold.log();
            assert!(!cold.connect(), "{case}");
            assert_eq!(*cold.opened.lock().unwrap(), 0, "{case}");
            assert!(cold.sent.lock().unwrap().is_empty(), "{case}");
            assert_eq!(ui.calls(), vec!["enable_helper"], "{case}");
            let snapshot = cold.worker.snapshot();
            assert_eq!(snapshot.refocus_seq, 0, "{case}");
            assert_eq!(
                snapshot.skydive_helper.state,
                SkydiveHelperState::Connected,
                "{case}"
            );
            assert!(!cold.log().contains("あらかじめ"), "{case}");
            assert!(cold.log().starts_with(&log_before), "{case}");
        }
    }

    #[test]
    fn connecting_in_dry_run_never_opens_the_app() {
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let mut cold = cold_worker(&ui, || {});
        cold.worker.handle_command(RuntimeCommand::SetDryRun(true));
        assert!(!cold.connect());
        assert_eq!(*cold.opened.lock().unwrap(), 0);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert_eq!(cold.worker.snapshot().refocus_seq, 0);
        assert!(!cold.log().contains("あらかじめ"));
    }

    #[test]
    fn a_connection_that_did_not_succeed_opens_nothing() {
        for outcome in [
            HelperEnableOutcome::Cancelled,
            HelperEnableOutcome::NotFound,
            HelperEnableOutcome::Rejected("token".to_string()),
            HelperEnableOutcome::Failed("spawn".to_string()),
        ] {
            let ui = MockUi::idle();
            ui.set_state(UiState::NotRunning);
            ui.set_enable_outcome(outcome.clone());
            let mut cold = cold_worker(&ui, || {});
            assert!(!cold.connect(), "{outcome:?}");
            assert_eq!(*cold.opened.lock().unwrap(), 0, "{outcome:?}");
            assert_eq!(cold.worker.snapshot().refocus_seq, 0, "{outcome:?}");
        }
    }

    #[test]
    fn an_app_that_cannot_be_opened_after_connecting_leaves_the_connection_alone() {
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let mut cold = cold_worker(&ui, || {});
        *cold.fail.lock().unwrap() = Some(smb_skydive::AppLaunchError::Activation {
            hresult: -2147009770,
            detail: "not installed".to_string(),
        });

        assert!(cold.connect());

        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert_eq!(ui.calls(), vec!["enable_helper"]);
        let snapshot = cold.worker.snapshot();
        // 接続は「接続済み」のまま。接続の失敗としては扱わない。
        assert_eq!(snapshot.skydive_helper.state, SkydiveHelperState::Connected);
        assert!(cold.worker.helper_notice.is_none());
        assert_eq!(snapshot.refocus_seq, 0);
        let entry = snapshot
            .log
            .iter()
            .find(|entry| {
                entry
                    .message
                    .contains("あらかじめ起動しておくことはできませんでした")
            })
            .expect("the failure is logged");
        assert!(entry.message.contains(MOCK_APP_ID), "{}", entry.message);
        assert!(
            entry.message.contains("接続はそのままです"),
            "{}",
            entry.message
        );
        assert_eq!(entry.level, crate::model::LogLevel::Warning);
    }

    #[test]
    fn an_app_whose_window_is_not_seen_in_time_is_not_reopened_by_the_first_press() {
        // 起動は受け付けられたが、待っている間に画面が出なかった。
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let mut cold = cold_worker(&ui, || {});

        assert!(cold.connect());
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        // 確認できていないので、前面へ戻す合図は出さない。
        assert_eq!(cold.worker.snapshot().refocus_seq, 0);

        // 直後の押下は起動を待つだけで、アプリを開き直さない（再起動抑止を共有）。
        cold.press(2_000);
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert_eq!(ui.calls(), vec!["enable_helper"]);
    }

    #[test]
    fn a_press_made_while_the_app_was_being_opened_ahead_is_still_carried_out() {
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let appearing = ui.clone();
        let queue = Arc::new(Mutex::new(None::<QueueAdapter>));
        let during_launch = Arc::clone(&queue);
        let mut cold = cold_worker(&ui, move || {
            appearing.set_state(UiState::Idle);
            if let Some(adapter) = during_launch.lock().unwrap().as_ref() {
                adapter.push(AdapterEvent::Button(lower_short(
                    "rx-1",
                    TxSlot::Tx1,
                    2_500,
                )));
            }
        });
        *queue.lock().unwrap() = Some(cold.adapter.clone());

        assert!(cold.connect());
        cold.worker.tick_at(2_600);

        // 押下を待っていた起動ではないので、押下は捨てない。
        assert_eq!(ui.calls(), vec!["enable_helper", "start"]);
        assert_eq!(*cold.opened.lock().unwrap(), 1);
        assert!(!cold.log().contains("実行しませんでした"), "{}", cold.log());
    }

    // --- 2択ビート／Skydive のみ／Dot のみ（実際のアプリの構成）-----------------

    /// 押下で Skydive を始めるまでに行ったこと（単独アプリの経路と見比べる）。
    #[derive(Debug, PartialEq)]
    struct ColdOutcome {
        opened: usize,
        sent: Vec<String>,
        calls: Vec<&'static str>,
        state: smb_core::status::BridgeVisualState,
        app_launch: Option<String>,
        shortcut: Option<String>,
        result: Option<TargetResult>,
        hold: bool,
    }

    fn cold_outcome(cold: &Cold, ui: &MockUi) -> ColdOutcome {
        let snapshot = cold.worker.snapshot();
        let last = snapshot.skydive.last_result;
        ColdOutcome {
            opened: *cold.opened.lock().unwrap(),
            sent: cold.sent.lock().unwrap().clone(),
            calls: ui.calls(),
            state: snapshot.status.state,
            app_launch: last.as_ref().and_then(|last| last.app_launch.clone()),
            shortcut: last.as_ref().and_then(|last| last.shortcut.clone()),
            result: last.map(|last| last.result),
            hold: cold.worker.launch_display_hold.is_some(),
        }
    }

    /// Skydive の起動のしかた（アプリが出てくる／裏で待機している／権限で読めない／出てこない）。
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Start {
        NoProcessAppears,
        NoProcessBlocked,
        NoProcessNeverAppears,
        Standby,
    }

    fn start_in(target: Option<ButtonTarget>, start: Start) -> ColdOutcome {
        use smb_skydive::uia::fixtures;

        let ui = MockUi::idle();
        match start {
            Start::Standby => ui.set_custom(Some(fixtures::standby())),
            _ => ui.set_state(UiState::NotRunning),
        }
        let appearing = ui.clone();
        let mut cold = cold_worker_for(target, &ui, move || match start {
            Start::NoProcessAppears => appearing.set_state(UiState::Idle),
            Start::NoProcessBlocked => appearing.set_uipi_blocked(),
            Start::NoProcessNeverAppears | Start::Standby => {}
        });
        cold.start_skydive(2_000);
        // Dot には一切触れない。
        let dots = cold.dots.lock().unwrap();
        assert_eq!(
            (dots.opened, dots.control_reads),
            (0, 0),
            "{target:?} {start:?}"
        );
        assert!(dots.actions.is_empty(), "{target:?} {start:?}");
        drop(dots);
        cold_outcome(&cold, &ui)
    }

    #[test]
    fn skydive_is_brought_up_the_same_way_with_the_picker_and_with_skydive_only() {
        use smb_core::status::BridgeVisualState;

        for start in [
            Start::NoProcessAppears,
            Start::NoProcessBlocked,
            Start::NoProcessNeverAppears,
            Start::Standby,
        ] {
            // セレクターなし（単独アプリと同じ経路）が基準。
            let standalone = start_in(None, start);
            for target in [ButtonTarget::Skydive, ButtonTarget::Both] {
                assert_eq!(
                    start_in(Some(target), start),
                    standalone,
                    "{target:?} {start:?}"
                );
            }
            // 基準そのものが、期待する動きになっている。
            match start {
                Start::NoProcessAppears => {
                    assert_eq!(standalone.opened, 1);
                    assert!(standalone.sent.is_empty());
                    assert_eq!(standalone.calls, vec!["start"]);
                    assert_eq!(standalone.state, BridgeVisualState::Listening);
                    assert_eq!(standalone.app_launch.as_deref(), Some(MOCK_APP_ID));
                    assert_eq!(standalone.result, Some(TargetResult::Confirmed));
                    assert!(standalone.hold);
                }
                Start::NoProcessBlocked | Start::NoProcessNeverAppears => {
                    assert_eq!(standalone.opened, 1, "{start:?}");
                    assert!(standalone.sent.is_empty(), "{start:?}");
                    assert!(standalone.calls.is_empty(), "{start:?}");
                    assert!(
                        matches!(standalone.result, Some(TargetResult::Unconfirmed(_))),
                        "{start:?}"
                    );
                }
                Start::Standby => {
                    // 裏で待機しているときは、起動ショートカットだけ。
                    assert_eq!(standalone.opened, 0);
                    assert_eq!(standalone.sent, vec!["Ctrl+Shift+Space".to_string()]);
                    assert_eq!(standalone.app_launch, None);
                }
            }
        }
    }

    #[test]
    fn presses_made_while_the_app_was_starting_are_dropped_in_every_skydive_mode() {
        use smb_core::status::BridgeVisualState;

        for target in [ButtonTarget::Skydive, ButtonTarget::Both] {
            let ui = MockUi::idle();
            ui.set_state(UiState::NotRunning);
            let appearing = ui.clone();
            let queue = Arc::new(Mutex::new(
                None::<(QueueAdapter, AdapterEvent, AdapterEvent)>,
            ));
            let during_launch = Arc::clone(&queue);
            let mut cold = cold_worker_for(Some(target), &ui, move || {
                appearing.set_state(UiState::Idle);
                if let Some((adapter, first, second)) = during_launch.lock().unwrap().take() {
                    adapter.push(first);
                    adapter.push(second);
                }
            });
            *queue.lock().unwrap() =
                Some((cold.adapter.clone(), cold.button(2_500), cold.button(3_000)));

            cold.start_skydive(2_000);
            for now in [3_200, 3_400, 3_600] {
                cold.worker.tick_at(now);
            }

            // 開始の 1 回だけ。待っている間の 2 回は、止める操作にも 2択にもならない。
            assert_eq!(ui.calls(), vec!["start"], "{target:?}");
            assert_eq!(*cold.opened.lock().unwrap(), 1, "{target:?}");
            let snapshot = cold.worker.snapshot();
            assert_eq!(
                snapshot.status.state,
                BridgeVisualState::Listening,
                "{target:?}"
            );
            assert_eq!(snapshot.selector.phase, SelectorPhase::Idle, "{target:?}");
            assert!(
                cold.log()
                    .contains("Skydive の起動を待つ間に押された下ボタン 2 回は実行しませんでした"),
                "{target:?}: {}",
                cold.log()
            );
            assert!(cold.dots.lock().unwrap().actions.is_empty(), "{target:?}");

            // そのあとの押下は、ふつうに効く（聞き取り中なので、2択を出さずに止める）。
            cold.press(9_000);
            assert_eq!(ui.calls(), vec!["start", "stop"], "{target:?}");
        }
    }

    #[test]
    fn connecting_warms_skydive_up_in_both_skydive_modes_and_never_in_dot_only() {
        for (target, warms_up) in [
            (ButtonTarget::Both, true),
            (ButtonTarget::Skydive, true),
            (ButtonTarget::Dots, false),
        ] {
            let ui = MockUi::idle();
            ui.set_state(UiState::NotRunning);
            let appearing = ui.clone();
            let mut cold = cold_worker_for(Some(target), &ui, move || {
                appearing.set_state(UiState::Idle)
            });

            assert_eq!(cold.connect(), warms_up, "{target:?}");

            assert_eq!(
                *cold.opened.lock().unwrap(),
                usize::from(warms_up),
                "{target:?}"
            );
            // どのモードでも、接続しただけでは Mic もショートカットも Dot も動かない。
            assert_eq!(ui.calls(), vec!["enable_helper"], "{target:?}");
            assert!(cold.sent.lock().unwrap().is_empty(), "{target:?}");
            assert!(cold.dots.lock().unwrap().actions.is_empty(), "{target:?}");
            let snapshot = cold.worker.snapshot();
            assert_eq!(snapshot.refocus_seq, u64::from(warms_up), "{target:?}");
            assert_eq!(
                snapshot.skydive_helper.state,
                SkydiveHelperState::Connected,
                "{target:?}"
            );
            assert_eq!(cold.log().contains("あらかじめ"), warms_up, "{target:?}");
        }
    }

    #[test]
    fn a_dot_only_press_never_opens_the_skydive_app() {
        let ui = MockUi::idle();
        ui.set_state(UiState::NotRunning);
        let mut cold = cold_worker_for(Some(ButtonTarget::Dots), &ui, || {});
        cold.press(2_000);
        for now in [2_200, 2_400, 4_000, 9_000] {
            cold.worker.tick_at(now);
        }
        cold.press(10_000);
        cold.worker.tick_at(10_200);
        assert_eq!(*cold.opened.lock().unwrap(), 0);
        assert!(cold.sent.lock().unwrap().is_empty());
        assert!(ui.calls().is_empty());
        // 押下は Dot に届いている。
        assert!(cold.dots.lock().unwrap().opened > 0);
    }

    #[test]
    fn the_warm_up_and_cold_launch_logs_follow_the_display_language() {
        use smb_core::i18n::{with_language, Language};

        let japanese = |text: &str| text.chars().any(|c| ('\u{3000}'..='\u{9fff}').contains(&c));
        with_language(Language::En, || {
            // あらかじめ起動できた。
            let ui = MockUi::idle();
            ui.set_state(UiState::NotRunning);
            let appearing = ui.clone();
            let mut cold = cold_worker(&ui, move || appearing.set_state(UiState::Idle));
            assert!(cold.connect());
            let opened = format!("Skydive wasn't running, so it was opened ahead of time. Listening was not started. (App launch: {MOCK_APP_ID})");
            assert!(cold.log().contains(&opened), "{}", cold.log());

            // 画面を確認できなかった。
            let ui = MockUi::idle();
            ui.set_state(UiState::NotRunning);
            let mut cold = cold_worker(&ui, || {});
            assert!(cold.connect());
            let unseen = format!("Skydive was opened ahead of time, but its window hasn't been seen yet. Listening was not started. (App launch: {MOCK_APP_ID})");
            assert!(cold.log().contains(&unseen), "{}", cold.log());

            // 起動できなかった。
            let ui = MockUi::idle();
            ui.set_state(UiState::NotRunning);
            let mut cold = cold_worker(&ui, || {});
            *cold.fail.lock().unwrap() = Some(smb_skydive::AppLaunchError::Activation {
                hresult: -2147009770,
                detail: "not installed".to_string(),
            });
            assert!(cold.connect());
            let failed = format!("Skydive wasn't running and couldn't be opened ahead of time (Windows did not activate the app (0x80073B16: not installed) / app launch: {MOCK_APP_ID}). The Skydive control helper stays connected.");
            assert!(cold.log().contains(&failed), "{}", cold.log());

            // 押下でアプリを起動した記録と、待っている間の押下を捨てた記録。
            let ui = MockUi::idle();
            ui.set_state(UiState::NotRunning);
            let appearing = ui.clone();
            let queue = Arc::new(Mutex::new(None::<(QueueAdapter, AdapterEvent)>));
            let during_launch = Arc::clone(&queue);
            let mut cold = cold_worker(&ui, move || {
                appearing.set_state(UiState::Idle);
                if let Some((adapter, press)) = during_launch.lock().unwrap().take() {
                    adapter.push(press);
                }
            });
            *queue.lock().unwrap() = Some((cold.adapter.clone(), cold.button(2_500)));
            cold.press(2_000);
            let log = cold.log();
            assert!(
                log.contains("Ignored 1 lower-button press(es) made while Skydive was starting, so the new listening session isn't stopped."),
                "{log}"
            );
            let summary = cold
                .worker
                .snapshot()
                .skydive
                .last_result
                .expect("last result")
                .summary();
            assert!(
                summary.contains(&format!(" / app launch: {MOCK_APP_ID})")),
                "{summary}"
            );
            assert!(!japanese(&summary), "{summary}");
            for line in [&opened, &unseen, &failed] {
                assert!(!japanese(line));
            }
        });
    }

    #[test]
    fn the_shortcut_path_keeps_the_presses_that_follow_it() {
        // アプリを起動しない押下では、押下を捨てる処理は一切動かない（従来どおり）。
        let ui = MockUi::idle();
        let mut cold = cold_worker(&ui, || {});
        cold.press(2_000);
        cold.adapter.push(AdapterEvent::Button(lower_short(
            "rx-1",
            TxSlot::Tx1,
            2_100,
        )));
        cold.worker.tick_at(2_200);
        assert_eq!(ui.calls(), vec!["start", "stop"]);
        assert!(!cold.log().contains("実行しませんでした"));
        assert_eq!(*cold.opened.lock().unwrap(), 0);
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
