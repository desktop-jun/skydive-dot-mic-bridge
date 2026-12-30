//! 実 Windows 環境向けの依存の組み立て.
//!
//! GUI ワーカーは「読み取り専用プローブ」「モック受信機アダプタ（実機器への
//! 書き込み経路なし）」「Skydive コントローラ（Dry-Run 既定）」「HKCU Run
//! 自動起動バックエンド」を組み合わせる。ここには DJI 機器設定、Windows
//! ドライバー、Windows オーディオ設定を変更する処理は一切存在しない。

use std::path::PathBuf;
use std::sync::Arc;

use smb_core::config::AppConfig;
use smb_core::safety::AllowlistedCommandFrame;
use smb_core::trf;
use smb_core::volume_suppression::VolumeSuppressionGate;
use smb_dji::adapter::{
    AdapterError, AdapterEvent, EventWaker, MockReceiverAdapter, ReceiverAdapter,
};
use smb_dji::live::LiveReceiverAdapter;
use smb_skydive::app_launch::WindowsSkydiveAppLauncher;
use smb_skydive::controller::{ExecutionMode, SkydiveController};
use smb_skydive::helper_backend::HelperBackedSkydiveUi;
use smb_skydive::shortcut::WindowsShortcutSender;
use smb_skydive::uia::{LightSignal, SkydiveUiBackend, UiError, UiSnapshot};

use crate::autostart::{AutoStartBackend, WindowsAutoStart};
use crate::model::DiagnosticMode;
use crate::runtime::{
    spawn_worker_with, HelperControl, UpdateNotifier, WindowsDetectionProbe, WorkerHandle,
    WorkerOptions,
};
use crate::storage;

/// GUI ワーカーへ渡す起動時の依存一式.
pub struct GuiSetup {
    /// 読み込んだアプリ設定.
    pub config: AppConfig,
    /// 設定の保存先パス.
    pub config_path: PathBuf,
    /// 自動起動バックエンド（この段階では未変更。ユーザーが ON にした時のみ更新）.
    pub autostart: WindowsAutoStart,
    /// 現在の自動起動状態（HKCU Run の読み取り結果）.
    pub autostart_enabled: bool,
}

/// The language Windows is displayed in for this user.
pub fn system_language() -> smb_core::i18n::Language {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: the function takes no arguments and only reads a user setting.
    smb_core::i18n::Language::from_windows_langid(unsafe { GetUserDefaultUILanguage() })
}

/// Display all text in the language chosen by `setting` from now on.
///
/// Only the application's own start-up and its window call this. Tests use
/// [`smb_core::i18n::with_language`] instead.
pub fn apply_language(setting: smb_core::i18n::LanguageSetting) {
    smb_core::i18n::set_language(setting.resolve(system_language()));
}

/// 設定と自動起動状態を読み取り専用で読み込み、GUI ワーカー起動の準備をする.
///
/// レジストリの書き込み・ドライバー操作・オーディオ設定変更は行わない。
pub fn prepare_gui() -> Result<GuiSetup, String> {
    let config_path = storage::default_config_path();
    let loaded = storage::load_config(&config_path);
    let autostart = WindowsAutoStart::for_current_exe().map_err(|err| {
        trf!(
            "自動起動バックエンドの初期化に失敗しました: {err}",
            "Couldn't initialize Start with Windows: {err}"
        )
    })?;
    let autostart_enabled = autostart.is_enabled().map_err(|err| {
        trf!(
            "自動起動設定の読み取りに失敗しました: {err}",
            "Couldn't read the Start with Windows setting: {err}"
        )
    })?;
    let mut config = loaded.config;
    // 操作の ON/OFF は「下ボタンで操作する」の 1 つだけで、エンジンの
    // マスタースイッチは常に有効にする（古い設定ファイルの `master_enabled: false`
    // で操作できない状態に閉じ込めない）。初回起動や破損からの復旧では、受信機の
    // スイッチは最初の状態（ON）になる。
    config.master_enabled = true;
    // 音量アップ抑止もユーザー設定にしない（下ボタンで Skydive を操作できる間は
    // 常に自動で抑止する）。古い config.json の `suppress_dji_volume_up: false`
    // をここで true に戻し、OFF に固定されたままにならないようにする。
    config.suppress_dji_volume_up = true;
    Ok(GuiSetup {
        config,
        config_path,
        autostart,
        autostart_enabled,
    })
}

/// 準備済みの依存から GUI 用のワーカーを起動する.
///
/// 起動直後の Dry-Run は有効（読取・意図ログのみ）で、Skydive コントローラも
/// Dry-Run で初期化する。実操作はユーザーが Dry-Run を解除した時のみ行う。
pub fn spawn_gui_worker(setup: GuiSetup, notifier: Option<UpdateNotifier>) -> WorkerHandle {
    let options = WorkerOptions {
        enable_selector: true,
        config: setup.config,
        config_path: setup.config_path,
        autostart_enabled: setup.autostart_enabled,
        dry_run: true,
        diagnostic_mode: DiagnosticMode::Normal,
        startup_notice: None,
    };
    spawn_worker_with(
        MockReceiverAdapter::new(),
        move || {
            SkydiveController::new(
                SelfCheckUi,
                WindowsShortcutSender::new(),
                ExecutionMode::DryRun,
            )
        },
        WindowsDetectionProbe::new(),
        Box::new(setup.autostart),
        options,
        notifier,
    )
}

/// GUI 向けの受信機アダプタ（実機ライブ優先、初期化失敗時のみモックへ退避）.
///
/// 実機ライブはゼロドライバーの HID COL01 読み取りと、既に WinUSB に
/// バインド済みのときだけ動く受動 Bulk で構成される。ドライバー変更や
/// 機器設定の書き込みは行わない。
enum GuiReceiverAdapter {
    /// 実機ライブアダプタ（通常の GUI 起動）.
    Live(LiveReceiverAdapter),
    /// ライブ初期化に失敗した場合のモック（実機操作は行わない）.
    MockFallback(MockReceiverAdapter),
}

impl ReceiverAdapter for GuiReceiverAdapter {
    type Error = AdapterError;

    fn drain_events(&mut self) -> Result<Vec<AdapterEvent>, Self::Error> {
        match self {
            Self::Live(adapter) => adapter.drain_events(),
            Self::MockFallback(adapter) => adapter.drain_events(),
        }
    }

    fn transmit(&mut self, frame: &AllowlistedCommandFrame) -> Result<(), Self::Error> {
        match self {
            Self::Live(adapter) => adapter.transmit(frame),
            Self::MockFallback(adapter) => adapter.transmit(frame),
        }
    }

    fn rescan(&mut self) {
        if let Self::Live(adapter) = self {
            adapter.rescan();
        }
    }

    fn refresh_devices(&mut self) {
        if let Self::Live(adapter) = self {
            adapter.refresh_devices();
        }
    }

    fn set_waker(&mut self, waker: EventWaker) {
        if let Self::Live(adapter) = self {
            adapter.set_waker(waker);
        }
    }

    fn volume_suppression_gate(&self) -> Option<Arc<VolumeSuppressionGate>> {
        match self {
            Self::Live(adapter) => adapter.volume_suppression_gate(),
            // モック退避時は実機操作もフック設置も行わない。
            Self::MockFallback(_) => None,
        }
    }
}

/// 実機器へ接続する通常の GUI 用ワーカーを起動する.
///
/// `dry_run=false` で始める。操作の ON/OFF は「下ボタンで操作する」の
/// 1 つだけ（別の「一時停止」はない）。スイッチは最初から ON で、ON のとき
/// だけ実際の `Skydive` 操作（UI Automation / ショートカット）が動く。
pub fn spawn_gui_worker_live(setup: GuiSetup, notifier: Option<UpdateNotifier>) -> WorkerHandle {
    let mut config = setup.config;
    config.normalize();
    // 音量アップ抑止は設定なしで自動（下ボタンで Skydive を操作できる間だけ有効）。
    config.suppress_dji_volume_up = true;
    let (adapter, startup_notice) = {
        // HID 読み取りの最速パスと実行時ポリシー更新で共有する抑止ゲート。
        // 既定は非武装で、`refresh_volume_suppression` がポリシー（操作 ON＋
        // 有効な押下）を反映したときだけ動く。
        let gate = Arc::new(VolumeSuppressionGate::new());
        match LiveReceiverAdapter::start_hid_only(gate) {
            Ok(adapter) => (GuiReceiverAdapter::Live(adapter), None),
            Err(err) => (
                GuiReceiverAdapter::MockFallback(MockReceiverAdapter::new()),
                Some(trf!(
                    "実機ライブ受信機アダプタを初期化できませんでした（実機操作は行わずモックで継続します）: {err}",
                    "Couldn't initialize the live receiver adapter (continuing with a mock, without controlling real devices): {err}"
                )),
            ),
        }
    };
    let autostart = setup.autostart;
    let options = WorkerOptions {
        enable_selector: true,
        config,
        config_path: setup.config_path,
        autostart_enabled: setup.autostart_enabled,
        dry_run: false,
        diagnostic_mode: DiagnosticMode::Normal,
        startup_notice,
    };
    spawn_worker_with(
        adapter,
        move || {
            // Skydive.exe のプロセスが 1 つも無いときだけ、公式のアプリ起動
            //（スタートメニューの Skydive と同じ）で立ち上げる。裏で待機して
            // いるときは、これまでどおり起動ショートカットだけを送る。
            // 「Skydive に接続…」が成功した直後にも、同じ条件であらかじめ
            // 立ち上げておく（聞き取りは始めない）。
            // Dry-Run の self-check 用ワーカー（[`spawn_gui_worker`]）と、昇格した
            // 操作ヘルパーのコントローラには付けない。
            SkydiveController::new(
                WorkerUia::create(),
                WindowsShortcutSender::new(),
                ExecutionMode::Live,
            )
            .with_app_launcher(WindowsSkydiveAppLauncher::new())
        },
        WindowsDetectionProbe::new(),
        Box::new(autostart),
        options,
        notifier,
    )
}

struct SelfCheckUi;

impl SkydiveUiBackend for SelfCheckUi {
    fn snapshot(&self) -> Result<UiSnapshot, UiError> {
        Ok(smb_skydive::uia::fixtures::idle())
    }

    fn start_listening(&self) -> Result<(), UiError> {
        Err(UiError::NotRunning)
    }
    fn stop_listening(&self) -> Result<(), UiError> {
        Err(UiError::NotRunning)
    }
    fn stop_task(&self) -> Result<(), UiError> {
        Err(UiError::NotRunning)
    }
    fn stop_composer(&self) -> Result<(), UiError> {
        Err(UiError::NotRunning)
    }
}

impl HelperControl for SelfCheckUi {
    fn helper_status(&self) -> smb_skydive::HelperStatus {
        smb_skydive::HelperStatus::Disconnected
    }
    fn enable_helper(&mut self) -> smb_skydive::HelperEnableOutcome {
        smb_skydive::HelperEnableOutcome::Failed("self-check uses a fake UI".into())
    }
    fn disable_helper(&mut self) {}
}

/// ワーカースレッド上で生成し、そのスレッドだけで使う UI Automation バックエンド.
///
/// 実体は [`HelperBackedSkydiveUi`]（極小昇格ヘルパー `smb-skydive-helper.exe` への
/// 名前付きパイプ接続＋未接続時はローカル読み取りへのフォールバック）。
/// [`HelperBackedSkydiveUi`] は COM アパートメント親和性を持つため、[`spawn_worker_with`]
/// のファクトリ（ワーカースレッド内で実行される）から [`WorkerUia::create`] を呼んで
/// 生成し、別スレッドへの移動は行わない（`unsafe impl Send` も不要）。
/// 生成に失敗した場合は理由を保持し、以後の呼び出しへ同じ失敗を返す。
/// ドロップ時は [`HelperBackedSkydiveUi`] 自身が Shutdown 送信＋切断を行う（孤児ゼロ）。
enum WorkerUia {
    /// 初期化に成功したバックエンド（大きいのでヒープに置く）.
    Ready(Box<HelperBackedSkydiveUi>),
    /// 初期化に失敗した理由.
    Unavailable(String),
}

impl WorkerUia {
    /// 呼び出しスレッド上で UI Automation バックエンドを生成する.
    fn create() -> Self {
        match HelperBackedSkydiveUi::new() {
            Ok(uia) => Self::Ready(Box::new(uia)),
            Err(err) => Self::Unavailable(format!("{err:?}")),
        }
    }

    fn unavailable(message: &str) -> UiError {
        UiError::AutomationUnavailable(message.to_string())
    }
}

impl SkydiveUiBackend for WorkerUia {
    fn snapshot(&self) -> Result<UiSnapshot, UiError> {
        match self {
            Self::Ready(uia) => uia.snapshot(),
            Self::Unavailable(message) => Err(Self::unavailable(message)),
        }
    }

    /// 待機中に周期的に確認するのはこの軽量信号だけ（Skydive のプロセスへは問い合わせない）。
    /// 初期化に失敗している場合は信号がないので、読み取りの失敗がそのまま表示される。
    fn light_signal(&self) -> Option<LightSignal> {
        match self {
            Self::Ready(uia) => uia.light_signal(),
            Self::Unavailable(_) => None,
        }
    }

    fn start_listening(&self) -> Result<(), UiError> {
        match self {
            Self::Ready(uia) => uia.start_listening(),
            Self::Unavailable(message) => Err(Self::unavailable(message)),
        }
    }

    fn stop_listening(&self) -> Result<(), UiError> {
        match self {
            Self::Ready(uia) => uia.stop_listening(),
            Self::Unavailable(message) => Err(Self::unavailable(message)),
        }
    }

    fn stop_task(&self) -> Result<(), UiError> {
        match self {
            Self::Ready(uia) => uia.stop_task(),
            Self::Unavailable(message) => Err(Self::unavailable(message)),
        }
    }

    fn stop_composer(&self) -> Result<(), UiError> {
        match self {
            Self::Ready(uia) => uia.stop_composer(),
            Self::Unavailable(message) => Err(Self::unavailable(message)),
        }
    }
}

impl HelperControl for WorkerUia {
    fn helper_status(&self) -> smb_skydive::HelperStatus {
        match self {
            Self::Ready(uia) => uia.helper_status(),
            Self::Unavailable(message) => smb_skydive::HelperStatus::Error(trf!(
                "Skydive の読み取りを初期化できませんでした（{message}）",
                "Couldn't start reading Skydive ({message})"
            )),
        }
    }

    fn enable_helper(&mut self) -> smb_skydive::HelperEnableOutcome {
        match self {
            Self::Ready(uia) => uia.enable_helper(),
            Self::Unavailable(message) => smb_skydive::HelperEnableOutcome::Failed(message.clone()),
        }
    }

    fn disable_helper(&mut self) {
        if let Self::Ready(uia) = self {
            uia.disable_helper();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smb_skydive::HelperStatus;

    #[test]
    fn worker_uia_is_created_and_used_on_the_worker_thread() {
        let joined = std::thread::spawn(|| WorkerUia::create().snapshot().is_ok())
            .join()
            .expect("worker thread panicked");
        assert!(
            joined,
            "UI Automation スナップショットの読み取りはワーカースレッドで成功するべき"
        );
    }

    #[test]
    fn worker_uia_offers_the_light_signal_so_waiting_never_reads_the_skydive_ui() {
        // 実機用のバックエンドが軽量信号を返さないと、ワーカーは 1 秒ごとに
        // Skydive の画面を読む従来の動作に戻ってしまう。
        let has_signal = std::thread::spawn(|| WorkerUia::create().light_signal().is_some())
            .join()
            .expect("worker thread panicked");
        assert!(has_signal);
        assert!(WorkerUia::Unavailable("x".to_string())
            .light_signal()
            .is_none());
    }

    #[test]
    fn worker_uia_reports_initialization_failure_on_every_operation() {
        let uia = WorkerUia::Unavailable("初期化失敗（テスト）".to_string());
        assert!(matches!(
            uia.snapshot(),
            Err(UiError::AutomationUnavailable(_))
        ));
        assert!(matches!(
            uia.start_listening(),
            Err(UiError::AutomationUnavailable(_))
        ));
        assert!(matches!(
            uia.stop_listening(),
            Err(UiError::AutomationUnavailable(_))
        ));
        assert!(matches!(
            uia.stop_task(),
            Err(UiError::AutomationUnavailable(_))
        ));
        assert!(matches!(
            uia.stop_composer(),
            Err(UiError::AutomationUnavailable(_))
        ));
    }

    #[test]
    fn worker_uia_starts_disconnected_without_a_helper() {
        let mut uia = WorkerUia::Unavailable("初期化失敗（テスト）".to_string());
        assert!(matches!(uia.helper_status(), HelperStatus::Error(_)));
        assert!(!uia.is_helper_connected());
        assert!(matches!(
            uia.enable_helper(),
            smb_skydive::HelperEnableOutcome::Failed(_)
        ));
        // 切断は未接続でも安全（パニックしない）。
        uia.disable_helper();
    }
}
