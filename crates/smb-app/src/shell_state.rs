//! トレイと画面ホスト（WebView2）の状態遷移。Win32 を呼ばない純粋な処理。

use smb_core::status::BridgeVisualState;

/// 「聞いています」（青）の間だけ使う点滅の周期。
pub const BLINK_INTERVAL_MS: u32 = 700;
/// 点滅の暗い側のアイコン番号（0..6 は [`BridgeVisualState::ALL`] の順）。
pub const DIM_LISTENING_ICON: usize = 6;
/// トレイアイコンの枚数。
pub const TRAY_ICON_COUNT: usize = 7;

fn state_icon(state: BridgeVisualState) -> usize {
    BridgeVisualState::ALL
        .iter()
        .position(|candidate| *candidate == state)
        .unwrap_or(0)
}

/// 点滅タイマーへの指示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerCommand {
    /// 変更しない。
    Keep,
    /// 開始する。
    Start,
    /// 停止する。
    Stop,
}

/// 状態を観測した結果、トレイで行うこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayChange {
    /// 表示するアイコン番号。
    pub icon: usize,
    /// 点滅タイマー。
    pub timer: TimerCommand,
    /// 「停止を確認できない」（赤）に入った瞬間だけ `true`。
    pub alert: bool,
}

/// トレイアイコンの見た目の状態。
#[derive(Debug, Default)]
pub struct TrayVisual {
    state: Option<BridgeVisualState>,
    dim: bool,
}

impl TrayVisual {
    fn icon(&self) -> usize {
        match self.state {
            Some(BridgeVisualState::Listening) if self.dim => DIM_LISTENING_ICON,
            Some(state) => state_icon(state),
            None => state_icon(BridgeVisualState::Inactive),
        }
    }

    /// 最新の状態を反映する。同じ状態では点滅の位相もタイマーも変えない。
    pub fn observe(&mut self, state: BridgeVisualState) -> TrayChange {
        let previous = self.state.replace(state);
        let mut change = TrayChange {
            icon: 0,
            timer: TimerCommand::Keep,
            alert: false,
        };
        if previous != Some(state) {
            self.dim = false;
            if state == BridgeVisualState::Listening {
                change.timer = TimerCommand::Start;
            } else if previous == Some(BridgeVisualState::Listening) {
                change.timer = TimerCommand::Stop;
            }
            change.alert = state == BridgeVisualState::StopUnconfirmedAlert;
        }
        change.icon = self.icon();
        change
    }

    /// タイマーの 1 回分。青でなければ `None`（タイマーは止めてよい）。
    pub fn blink(&mut self) -> Option<usize> {
        (self.state == Some(BridgeVisualState::Listening)).then(|| {
            self.dim = !self.dim;
            self.icon()
        })
    }
}

/// 「ダッシュボードを前面へ戻す」合図（累計回数）の受け取り。
///
/// 合図は届いた時点で使い切る。隠している間（トレイ常駐中）や最小化中に届いた
/// 合図では前面へ出さず、後で表示したときに持ち越すこともしない。
#[derive(Debug, Default)]
pub struct RefocusLatch {
    seen: u64,
}

impl RefocusLatch {
    /// 最新の累計回数とウィンドウの状態を受け取る。いま前面へ戻すなら `true`。
    pub fn observe(&mut self, seq: u64, visible: bool, minimized: bool) -> bool {
        let raised = seq > self.seen;
        self.seen = seq;
        raised && visible && !minimized
    }
}

/// 画面（WebView2）の段階。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PagePhase {
    /// WebView2 はない（トレイ常駐中、または作成に失敗した）。
    #[default]
    Absent,
    /// 作成中（作成中はメッセージが処理されるため、二重に作らない）。
    Creating,
    /// 作成済みでページの読み込み待ち。
    Loading,
    /// 表示内容を送れる。
    Ready,
}

/// ウィンドウの表示状態に合わせて行うこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAction {
    /// 何もしない。
    None,
    /// WebView2 を作る。
    Create,
    /// WebView2 を破棄する。
    Destroy,
}

/// 「隠れている間は WebView2 を持たない」を管理する。
#[derive(Debug, Default)]
pub struct PageHost {
    phase: PagePhase,
}

impl PageHost {
    /// 起動時に作成を済ませた状態。
    pub fn loading() -> Self {
        Self {
            phase: PagePhase::Loading,
        }
    }

    /// 現在の段階。
    pub fn phase(&self) -> PagePhase {
        self.phase
    }

    /// 表示状態との差を解消するための操作を返し、段階を進める。
    pub fn sync(&mut self, visible: bool) -> HostAction {
        match (self.phase, visible) {
            (PagePhase::Absent, true) => {
                self.phase = PagePhase::Creating;
                HostAction::Create
            }
            (PagePhase::Loading | PagePhase::Ready, false) => {
                self.phase = PagePhase::Absent;
                HostAction::Destroy
            }
            _ => HostAction::None,
        }
    }

    /// 作成できた。`false` なら作成中に隠れたので、呼び出し側で破棄する。
    pub fn created(&mut self, visible: bool) -> bool {
        self.phase = if visible {
            PagePhase::Loading
        } else {
            PagePhase::Absent
        };
        visible
    }

    /// 作成に失敗した（次に表示するときに作り直す）。
    pub fn failed(&mut self) {
        self.phase = PagePhase::Absent;
    }

    /// ページから読み込み完了が届いた。
    pub fn ready(&mut self) {
        if matches!(self.phase, PagePhase::Loading | PagePhase::Ready) {
            self.phase = PagePhase::Ready;
        }
    }

    /// 表示内容を送ってよいか。
    pub fn can_push(&self) -> bool {
        self.phase == PagePhase::Ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use BridgeVisualState as V;

    #[test]
    fn each_of_the_six_states_has_its_own_icon() {
        let mut icons: Vec<usize> = V::ALL
            .iter()
            .map(|&state| TrayVisual::default().observe(state).icon)
            .collect();
        icons.sort_unstable();
        assert_eq!(icons, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn only_listening_blinks_and_the_timer_stops_on_leaving() {
        let mut visual = TrayVisual::default();
        assert_eq!(visual.observe(V::Ready).timer, TimerCommand::Keep);
        assert_eq!(visual.blink(), None);

        let start = visual.observe(V::Listening);
        assert_eq!(start.timer, TimerCommand::Start);
        assert_eq!(visual.blink(), Some(DIM_LISTENING_ICON));
        // 200ms ごとの更新で同じ状態が届いても、暗い側を保つ。
        let same = visual.observe(V::Listening);
        assert_eq!(
            (same.icon, same.timer),
            (DIM_LISTENING_ICON, TimerCommand::Keep)
        );
        assert_eq!(visual.blink(), Some(start.icon));

        visual.blink();
        let stop = visual.observe(V::TaskRunning);
        assert_eq!(stop.timer, TimerCommand::Stop);
        assert_ne!(stop.icon, DIM_LISTENING_ICON);
        assert_eq!(visual.blink(), None);
    }

    #[test]
    fn the_alert_fires_once_per_entry_into_red() {
        let mut visual = TrayVisual::default();
        assert!(visual.observe(V::StopUnconfirmedAlert).alert);
        assert!(!visual.observe(V::StopUnconfirmedAlert).alert);
        assert!(!visual.observe(V::Ready).alert);
        assert!(visual.observe(V::StopUnconfirmedAlert).alert);
    }

    #[test]
    fn the_dashboard_is_brought_back_once_per_signal_and_only_while_shown() {
        let mut latch = RefocusLatch::default();
        // 合図なし（起動時や通常の更新）では何もしない。
        assert!(!latch.observe(0, true, false));
        // 合図 1 回につき 1 回だけ。
        assert!(latch.observe(1, true, false));
        assert!(!latch.observe(1, true, false));
        assert!(latch.observe(2, true, false));

        // トレイに隠れている間・最小化中は前面へ出さず、後で表示しても出さない。
        assert!(!latch.observe(3, false, false));
        assert!(!latch.observe(3, true, false));
        assert!(!latch.observe(4, true, true));
        assert!(!latch.observe(4, true, false));
        // その後の新しい合図には応える。
        assert!(latch.observe(5, true, false));
    }

    #[test]
    fn hiding_destroys_the_page_and_showing_recreates_it() {
        let mut host = PageHost::loading();
        assert_eq!(host.sync(true), HostAction::None);
        host.ready();
        assert!(host.can_push());

        assert_eq!(host.sync(false), HostAction::Destroy);
        assert_eq!(host.phase(), PagePhase::Absent);
        assert!(!host.can_push());
        assert_eq!(host.sync(false), HostAction::None);
        host.ready(); // 破棄後に届いた古い通知は無視する。
        assert_eq!(host.phase(), PagePhase::Absent);

        assert_eq!(host.sync(true), HostAction::Create);
        assert_eq!(host.sync(true), HostAction::None);
        assert!(host.created(true));
        assert!(!host.can_push());
        host.ready();
        assert!(host.can_push());
    }

    #[test]
    fn hiding_during_creation_or_a_failure_leaves_no_page() {
        let mut host = PageHost::default();
        assert_eq!(host.sync(true), HostAction::Create);
        assert_eq!(host.sync(false), HostAction::None);
        assert!(!host.created(false));
        assert_eq!(host.phase(), PagePhase::Absent);

        assert_eq!(host.sync(true), HostAction::Create);
        host.failed();
        assert_eq!(host.sync(true), HostAction::Create);
    }
}
