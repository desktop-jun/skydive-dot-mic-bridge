//! システムトレイ常駐アイコン（`Shell_NotifyIconW`）と右クリックメニュー.
//!
//! トレイメニューから実行できるのは、アプリ内の状態切替（「下ボタンで Skydive を
//! 操作」の ON/OFF、Dry-Run 切替、診断モード切替）、匿名診断レポートの保存、
//! ダッシュボード表示、安全終了のみである。DJI 機器設定・Windows ドライバー・Windows オーディオ設定
//! へ影響する操作はここには存在しない。

use std::mem::size_of;

use smb_core::status::BridgeVisualState;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_INFOTIP_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, PostMessageW,
    SetForegroundWindow, TrackPopupMenuEx, HICON, IDI_APPLICATION, MENU_ITEM_FLAGS, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

use crate::icon::TrayIcons;
use crate::model::DashboardSnapshot;
use crate::shell_state::TrayVisual;
use crate::APP_TITLE;

/// トレイアイコンのコールバックメッセージ（`WM_APP + 1`）.
pub const WM_TRAYICON: u32 = 0x8000 + 1;

/// トレイアイコンの識別子（`NOTIFYICONDATAW::uID`）.
pub const TRAY_ICON_ID: u32 = 1;

const CMD_OPEN: usize = 1;
const CMD_TOGGLE_BUTTON_CONTROL: usize = 2;
const CMD_TOGGLE_DRY_RUN: usize = 3;
const CMD_TOGGLE_DIAGNOSTIC_MODE: usize = 4;
const CMD_EXPORT_DIAGNOSTICS: usize = 5;
const CMD_EXIT: usize = 6;
const CMD_DISMISS_WARNING: usize = 7;

/// トレイの右クリックメニューで選ばれた操作.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// ダッシュボードウィンドウを表示する.
    OpenDashboard,
    /// 許可済みの受信機の「下ボタンで Skydive を操作」を指定の状態にする
    /// （画面中央のスイッチと同じもの）.
    SetButtonControl(bool),
    /// Dry-Run モードを切り替える.
    ToggleDryRun,
    /// 詳細ログ表示（診断モード）を切り替える.
    ToggleDiagnosticMode,
    /// 匿名診断レポートを保存する.
    ExportDiagnostics,
    /// 「聞き取りの停止を確認できない」警告を確認済みにする.
    DismissWarning,
    /// アプリを安全終了する.
    Exit,
}

/// 文字列を NUL 終端 UTF-16 へ変換する.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 固定長 `u16` バッファへ NUL 終端付きで文字列を写す（収まらない分は切り詰め）.
fn copy_wide(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let Some(last) = dst.len().checked_sub(1) else {
        return;
    };
    for (slot, unit) in dst.iter_mut().take(last).zip(text.encode_utf16()) {
        *slot = unit;
    }
}

/// 別スレッドから `SendMessage` 相当で使うため、`HWND` をそのまま保持する.
struct RawHwnd(isize);

// SAFETY: HWND は Win32 のカーネルオブジェクトハンドルであり、トレイ側からは
// スレッドをまたいだメッセージ送信（NIM_MODIFY 等）にのみ使う。
unsafe impl Send for RawHwnd {}

/// `Shell_NotifyIconW` をラップしたトレイ常駐アイコン.
pub struct TrayIcon {
    hwnd: RawHwnd,
    icons: TrayIcons,
    current: usize,
    added: bool,
    tooltip: String,
}

impl TrayIcon {
    /// 指定ウィンドウに紐付くトレイアイコンを追加する.
    pub fn new(hwnd: HWND) -> Self {
        let mut tray = Self {
            hwnd: RawHwnd(hwnd.0),
            icons: TrayIcons::new(),
            // 最初のスナップショットが届くまでは灰色。
            current: TrayVisual::default()
                .observe(BridgeVisualState::Inactive)
                .icon,
            added: false,
            tooltip: APP_TITLE.to_string(),
        };
        tray.add();
        tray
    }

    fn icon(&self) -> HICON {
        // SAFETY: OS の共有アイコンの取得のみ。
        self.icons
            .get(self.current)
            .unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() })
    }

    /// アイコンを（再）登録する。起動直後の登録失敗や explorer 再起動
    /// （`TaskbarCreated`）の後に呼ぶ。
    pub fn add(&mut self) {
        let mut data = self.data();
        data.uFlags = NOTIFY_ICON_DATA_FLAGS(NIF_ICON.0 | NIF_MESSAGE.0 | NIF_TIP.0);
        data.uCallbackMessage = WM_TRAYICON;
        copy_wide(&mut data.szTip, &self.tooltip);
        // SAFETY: `data` は cbSize 設定済みの有効な NOTIFYICONDATAW。
        self.added = unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() };
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(self.hwnd.0),
            uID: TRAY_ICON_ID,
            hIcon: self.icon(),
            ..Default::default()
        }
    }

    /// トレイアイコンを追加できたか.
    pub fn is_added(&self) -> bool {
        self.added
    }

    /// アイコン（色）を切り替える。変化がなければ何もしない。
    pub fn set_icon(&mut self, index: usize) {
        if self.current == index {
            return;
        }
        self.current = index;
        self.modify(NIF_ICON);
    }

    /// ツールチップ（ホバー時の文字列）を更新する.
    pub fn set_tooltip(&mut self, text: &str) {
        if self.tooltip == text {
            return;
        }
        self.tooltip = text.to_string();
        self.modify(NIF_TIP);
    }

    /// 未登録の間は値だけ保持し、次の `add` で反映する。
    fn modify(&self, flags: NOTIFY_ICON_DATA_FLAGS) {
        if !self.added {
            return;
        }
        let mut data = self.data();
        data.uFlags = flags;
        copy_wide(&mut data.szTip, &self.tooltip);
        // SAFETY: 有効な NOTIFYICONDATAW を渡している。
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    /// バルーン通知（NIF_INFO）を警告アイコン付きで表示する.
    pub fn notify(&self, title: &str, body: &str) {
        if !self.added {
            return;
        }
        let mut data = self.data();
        data.uFlags = NIF_INFO;
        copy_wide(&mut data.szInfoTitle, title);
        copy_wide(&mut data.szInfo, body);
        data.dwInfoFlags = NOTIFY_ICON_INFOTIP_FLAGS(NIIF_WARNING.0);
        // SAFETY: 有効な NOTIFYICONDATAW を渡している。
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }
}

/// 確認済みにできる停止の警告があるか。
fn has_stop_warning(snapshot: &DashboardSnapshot) -> bool {
    snapshot.status.state == BridgeVisualState::StopUnconfirmedAlert
        || snapshot.guard_warning.is_some()
}

/// トレイメニューに「下ボタンで Skydive を操作」を出すか（許可済みで、許可の
/// 手順の途中でないとき）。
fn button_control_item(snapshot: &DashboardSnapshot) -> bool {
    snapshot.consent.has_consent && !snapshot.consent.pending
}

/// 右クリックメニューを表示し、選択された操作を返す（キャンセル時は `None`）.
///
/// メニュー表示中はモーダルループがウィンドウプロシージャを再入するため、
/// UI 状態を借用せずに呼べる自由関数にしている。
pub fn show_menu(hwnd: HWND, snapshot: &DashboardSnapshot) -> Option<TrayAction> {
    // SAFETY: メニュー生成と表示のみで、Win32 の API 契約を満たしている。
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        append_item(
            menu,
            CMD_OPEN,
            "ダッシュボードを開く / Open dashboard",
            false,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        if has_stop_warning(snapshot) {
            append_item(
                menu,
                CMD_DISMISS_WARNING,
                "聞き取り停止の警告を確認済みにする / Dismiss warning",
                false,
            );
        }
        // 操作の ON/OFF は画面中央と同じ 1 つのスイッチ。受信機を許可するまでは
        // 切り替えるものがないので出さない（許可は実際の下ボタン押下でしか作れない）。
        if button_control_item(snapshot) {
            append_item(
                menu,
                CMD_TOGGLE_BUTTON_CONTROL,
                "下ボタンで Skydive を操作 / Control Skydive with the lower button",
                snapshot.consent.button_control,
            );
        }
        append_item(
            menu,
            CMD_TOGGLE_DRY_RUN,
            "Dry-Run（読取・意図ログのみ。実操作なし） / Dry-run",
            snapshot.dry_run,
        );
        append_item(
            menu,
            CMD_TOGGLE_DIAGNOSTIC_MODE,
            "診断・ログを開く / Diagnostics",
            false,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(
            menu,
            CMD_EXPORT_DIAGNOSTICS,
            "匿名診断レポート保存 / Export diagnostic report",
            false,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, CMD_EXIT, "終了 / Exit", false);

        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(hwnd);
        let flags = TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0 | TPM_BOTTOMALIGN.0 | TPM_LEFTALIGN.0;
        let chosen = TrackPopupMenuEx(menu, flags, point.x, point.y, hwnd, None).0 as usize;
        let _ = PostMessageW(
            hwnd,
            0,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        );
        let _ = DestroyMenu(menu);
        match chosen {
            CMD_OPEN => Some(TrayAction::OpenDashboard),
            CMD_TOGGLE_BUTTON_CONTROL => Some(TrayAction::SetButtonControl(
                !snapshot.consent.button_control,
            )),
            CMD_TOGGLE_DRY_RUN => Some(TrayAction::ToggleDryRun),
            CMD_TOGGLE_DIAGNOSTIC_MODE => Some(TrayAction::ToggleDiagnosticMode),
            CMD_EXPORT_DIAGNOSTICS => Some(TrayAction::ExportDiagnostics),
            CMD_EXIT => Some(TrayAction::Exit),
            CMD_DISMISS_WARNING => Some(TrayAction::DismissWarning),
            _ => None,
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let data = self.data();
            // SAFETY: 自分が追加したトレイアイコンの削除のみを行う。
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            self.added = false;
        }
    }
}

/// メニュー項目を追加する（チェック状態付き）。
///
/// # Safety
/// `menu` は有効な `HMENU` でなければならない。
unsafe fn append_item(
    menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    id: usize,
    label: &str,
    checked: bool,
) {
    let text = wide(label);
    let flags = if checked {
        MENU_ITEM_FLAGS(MF_STRING.0 | MF_CHECKED.0)
    } else {
        MF_STRING
    };
    let _ = AppendMenuW(menu, flags, id, PCWSTR(text.as_ptr()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_wide_truncates_and_terminates() {
        let mut buf = [1u16; 6];
        copy_wide(&mut buf, "abcdefghij");
        // 5 文字 + NUL に収まる。
        assert_eq!(
            &buf[..5],
            "abcde".encode_utf16().collect::<Vec<_>>().as_slice()
        );
        assert_eq!(buf[5], 0);
    }

    #[test]
    fn copy_wide_handles_zero_length_buffer() {
        let mut buf: [u16; 0] = [];
        copy_wide(&mut buf, "x");
    }

    #[test]
    fn copy_wide_handles_empty_input() {
        let mut buf = [7u16; 4];
        copy_wide(&mut buf, "");
        assert_eq!(buf, [0, 0, 0, 0]);
    }

    #[test]
    fn wide_string_is_nul_terminated() {
        let w = wide("あA");
        assert_eq!(w.last(), Some(&0));
        assert_eq!(w.len(), 3);
    }
}
