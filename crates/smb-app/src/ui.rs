//! ダッシュボードウィンドウ（WebView2 を載せた Win32 トップレベルウィンドウ）と
//! トレイ常駐アプリのメッセージループ.
//!
//! 画面は埋め込みの HTML（[`crate::bridge::page_html`]）で、表示内容は
//! [`crate::model::DashboardSnapshot`] から作る。このモジュールには機器設定・
//! ドライバー・Windows オーディオ設定・既定マイクを変更する処理は存在せず、
//! 画面の操作は [`crate::bridge::decide`] で検証してワーカーへ渡すだけである。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;

use windows::core::{w, PCWSTR};
use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
use windows::Win32::Foundation::{
    GetLastError, GlobalFree, BOOL, COLORREF, ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS,
    HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW,
    GetWindow, GetWindowLongPtrW, IsIconic, IsWindowVisible, KillTimer, LoadCursorW, LoadIconW,
    MessageBoxW, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterDeviceNotificationW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE,
    DEVICE_NOTIFY_WINDOW_HANDLE, DEV_BROADCAST_DEVICEINTERFACE_W, GWLP_USERDATA, GW_CHILD, HICON,
    HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IDI_APPLICATION, MB_ICONINFORMATION, MB_OK,
    MINMAXINFO, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_CLOSE, WM_DESTROY,
    WM_DEVICECHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_GETMINMAXINFO, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_QUIT, WM_SETFOCUS, WM_SHOWWINDOW, WM_TIMER, WNDCLASSEXW,
    WNDCLASS_STYLES, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};
use wry::raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

use smb_core::status::BridgeVisualState;
use smb_core::{tr, trf};
use smb_diag::redact::redact_text;
use smb_dji::live::is_dji_hid_path;

use crate::bridge::{self, UiEffect, UiModel};
use crate::model::DashboardSnapshot;
use crate::overlay::{WM_OVERLAY_ADJUST_ENDED, WM_OVERLAY_MOVED, WM_OVERLAY_SCALED};
use crate::runtime::{OverlayChange, RuntimeCommand, UpdateNotifier, WorkerHandle};
use crate::shell_state::{
    HostAction, PageHost, PagePhase, RefocusLatch, TimerCommand, TrayVisual, BLINK_INTERVAL_MS,
};
use crate::tray::{show_menu, TrayAction, TrayIcon};
use crate::{storage, APP_TITLE, APP_VERSION};

/// ワーカーからの「スナップショット更新あり」通知に使う独自メッセージ.
const WM_APP_REFRESH: u32 = 0x8000 + 2;
/// 画面からの操作がキューに入ったことを知らせる独自メッセージ.
const WM_APP_ACTION: u32 = 0x8000 + 3;
/// ウィンドウの表示状態に合わせて WebView2 を作る・破棄する独自メッセージ。
/// `WM_SHOWWINDOW` 等の中では行わず、必ず投函してから処理する。
const WM_APP_PAGE: u32 = 0x8000 + 4;
/// 青点滅のタイマー ID。
const BLINK_TIMER: usize = 1;

/// 既定・最小のクライアント領域（96 DPI 基準）。
///
/// 画面は macOS の「システム設定」に倣った小さなユーティリティで、ホームは既定の
/// 大きさにも最小の大きさにも、日本語でも英語でもスクロールなしで収まる
/// （高さの見積もりは `assets/style.css` の冒頭を参照）。幅を広げても内容は中央の
/// 620px に収まる。作業領域に入りきらない場合は `place_window` が縮める
/// （フル HD の 175% で 540×537 程度。ホームはそこでも収まる）。
const DEFAULT_SIZE: (i32, i32) = (540, 560);
const MIN_SIZE: (i32, i32) = (480, 550);
/// 画面の背景色 #F5F5F7（ページの背景と同じ。読み込み前後で色が変わらないように）。
const CANVAS_RGB: (u8, u8, u8) = (0xF5, 0xF5, 0xF7);
const WINDOW_CLASS: PCWSTR = w!("SkydiveDotMicBridgeDashboard");
const CF_UNICODETEXT_FORMAT: u32 = 13;

/// 画面からの操作（JSON）の受け渡し。IPC と wnd_proc は同じ UI スレッド。
type ActionQueue = Rc<RefCell<VecDeque<String>>>;

/// 96 DPI 基準の論理座標を現在の DPI へ拡縮する.
fn scale(logical: i32, dpi: u32) -> i32 {
    let scaled = (i64::from(logical) * i64::from(dpi) + 48) / 96;
    i32::try_from(scaled).unwrap_or(i32::MAX)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// プロセスを Per-Monitor V2 の高 DPI 対応にする（既に設定済みなら無視）.
pub fn enable_per_monitor_dpi_awareness() {
    // SAFETY: プロセスの DPI 認識設定のみを変更し、他のプロセス・設定には触れない。
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// メッセージボックスを表示する（起動エラーの案内のみ）.
pub fn show_message(hwnd: HWND, title: &str, text: &str) {
    let title_w = wide(title);
    let text_w = wide(text);
    // SAFETY: 一時的に生成した UTF-16 文字列は呼び出し中ずっと有効。
    unsafe {
        let _ = MessageBoxW(
            hwnd,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// wry へ親ウィンドウを渡すためのハンドル（wry は別版の `windows` を使う）。
struct ParentWindow(NonZeroIsize);

impl HasWindowHandle for ParentWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(self.0));
        // SAFETY: ウィンドウは WebView より長く生存する（WM_DESTROY で先に破棄する）。
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

/// 埋め込みページ以外への移動を許可しない。
fn is_internal_url(url: &str) -> bool {
    url == "about:blank" || url.starts_with("data:text/html")
}

/// ウィンドウ全体を占める WebView2 を作る。
///
/// 生成中はメッセージが処理されるため、`UiState` を借用せずに呼ぶこと。
fn create_webview(
    hwnd: HWND,
    context: &mut WebContext,
    queue: ActionQueue,
) -> Result<WebView, String> {
    let parent = ParentWindow(
        NonZeroIsize::new(hwnd.0)
            .ok_or_else(|| tr!("ウィンドウがありません", "There is no window").to_string())?,
    );
    let hwnd_raw = hwnd.0;
    let (r, g, b) = CANVAS_RGB;
    WebViewBuilder::new_with_web_context(context)
        .with_html(bridge::page_html())
        .with_background_color((r, g, b, 255))
        .with_devtools(cfg!(debug_assertions))
        .with_browser_accelerator_keys(false)
        .with_default_context_menus(false)
        .with_hotkeys_zoom(false)
        .with_general_autofill_enabled(false)
        .with_navigation_handler(|url| is_internal_url(&url))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_drag_drop_handler(|_| true)
        .with_download_started_handler(|_, _| false)
        .with_focused(true)
        .with_ipc_handler(move |request| {
            // ここでは状態に触れず、キューへ積んで wnd_proc で処理する。
            queue.borrow_mut().push_back(request.into_body());
            // SAFETY: HWND は WebView より長く生存する。
            unsafe {
                let _ = PostMessageW(HWND(hwnd_raw), WM_APP_ACTION, WPARAM(0), LPARAM(0));
            }
        })
        .build(&parent)
        .map_err(|error| error.to_string())
}

/// `GWLP_USERDATA` に紐付けた [`UiState`] を一時的に借用して処理する.
///
/// # Safety
/// `hwnd` は本モジュールのメインウィンドウで、`UiState` ポインタが正しく
/// 設定されている必要がある。
unsafe fn with_state<T>(hwnd: HWND, f: impl FnOnce(&mut UiState) -> T) -> Option<T> {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiState;
    if raw.is_null() {
        None
    } else {
        Some(f(&mut *raw))
    }
}

unsafe fn send_command(state: &UiState, command: RuntimeCommand) -> bool {
    state
        .handle
        .as_ref()
        .is_some_and(|handle| handle.try_send(command))
}

/// アプリ全体の UI 状態.
struct UiState {
    hwnd: HWND,
    overlay: crate::overlay::OverlayWindow,
    handle: Option<WorkerHandle>,
    tray: TrayIcon,
    visual: TrayVisual,
    queue: ActionQueue,
    page: PageHost,
    /// ウィンドウを隠している間は `None`。`context` より先に破棄する（宣言順）。
    webview: Option<WebView>,
    /// WebView2 の作成中だけ取り出す。
    context: Option<WebContext>,
    /// 画面へ最後に送った内容。空なら次回は必ず送る。
    last_json: String,
    /// 画面の読み込み前に要求されたタブ。
    pending_tab: Option<&'static str>,
    last_warning_key: Option<String>,
    /// 通知済みの登録自動解除回数。
    seen_revocations: u64,
    /// 「前面へ戻す」合図の受け取り。
    refocus: RefocusLatch,
    /// The language preference the text was last switched to.
    language: Option<smb_core::i18n::LanguageSetting>,
}

impl Drop for UiState {
    fn drop(&mut self) {
        // アプリ終了時は所有者セッション（ListenGuard）の安全停止を試みる。
        // 停止確認できなかった場合はワーカーのログに警告が残る。
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
        }
    }
}

fn script(state: &UiState, code: &str) {
    if let Some(webview) = &state.webview {
        let _ = webview.evaluate_script(code);
    }
}

fn toast(state: &UiState, message: &str) {
    if let Ok(json) = serde_json::to_string(message) {
        script(state, &format!("window.smb&&smb.toast({json})"));
    }
}

fn show_tab(state: &mut UiState, tab: &'static str) {
    if state.page.can_push() {
        script(state, &format!("window.smb&&smb.showTab('{tab}')"));
    } else {
        state.pending_tab = Some(tab);
    }
}

/// Tell the page whether the on-screen prompt can be dragged now.
fn overlay_adjusting(state: &UiState, adjusting: bool) {
    script(
        state,
        &format!("window.smb&&smb.overlayAdjusting({adjusting})"),
    );
}

/// Bring the on-screen prompt up to date. It is never shown (and cannot be
/// moved about) while the lower button controls Skydive only.
fn sync_overlay(state: &UiState, snapshot: &DashboardSnapshot) {
    state.overlay.sync(
        snapshot.selector,
        snapshot.dry_run,
        snapshot.overlay,
        bridge::prompt_is_off(snapshot),
    );
}

/// 画面のスナップショットを WebView とトレイへ反映する.
unsafe fn refresh(state: &mut UiState) {
    let Some(snapshot) = state.handle.as_ref().map(WorkerHandle::snapshot) else {
        return;
    };
    if state.language != Some(snapshot.language) {
        // Switch the language, then ask the worker for a snapshot written in
        // it: the text of this one was produced before the switch.
        state.language = Some(snapshot.language);
        crate::wiring::apply_language(snapshot.language);
        send_command(state, RuntimeCommand::Wake);
    }
    sync_overlay(state, &snapshot);
    push_page(state, &snapshot);
    update_tray(state, &snapshot);
    let visible = IsWindowVisible(state.hwnd).as_bool();
    let minimized = IsIconic(state.hwnd).as_bool();
    if state
        .refocus
        .observe(snapshot.refocus_seq, visible, minimized)
    {
        bring_to_front(state.hwnd);
    }
}

/// 表示中のダッシュボードを前面へ戻す（表示状態・位置・大きさは変えない）。
///
/// 別のアプリが前面にいると、Windows は前面の切り替えを認めずタスクバーを
/// 点滅させるだけのことがある。そのときはフォーカスを取らず、重なり順だけを
/// 通常ウィンドウの最前面へ上げる（常に最前面にはしない）。
unsafe fn bring_to_front(hwnd: HWND) {
    if SetForegroundWindow(hwnd).as_bool() {
        return;
    }
    let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, keep);
    let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, keep);
}

/// 内容が変わったときだけ画面へ送る.
fn push_page(state: &mut UiState, snapshot: &DashboardSnapshot) {
    if !state.page.can_push() {
        return;
    }
    let json = UiModel::from_snapshot(snapshot).to_json();
    if json != state.last_json {
        script(state, &format!("window.smb&&smb.update({json})"));
        state.last_json = json;
    }
}

unsafe fn update_tray(state: &mut UiState, snapshot: &DashboardSnapshot) {
    // 起動直後にタスクバーが未準備だった場合は登録し直す。
    if !state.tray.is_added() {
        state.tray.add();
    }

    let change = state.visual.observe(snapshot.status.state);
    state.tray.set_icon(change.icon);
    state.tray.set_tooltip(&snapshot.status.tooltip_ja());
    match change.timer {
        TimerCommand::Start => {
            let _ = SetTimer(state.hwnd, BLINK_TIMER, BLINK_INTERVAL_MS, None);
        }
        TimerCommand::Stop => {
            let _ = KillTimer(state.hwnd, BLINK_TIMER);
        }
        TimerCommand::Keep => {}
    }

    if snapshot.binding_revocations > state.seen_revocations {
        state.tray.notify(
            tr!("マイクの登録を解除しました", "Mic registration removed"),
            tr!(
                "受信機の切断・再接続・2台目の接続、またはスリープ復帰のため自動で解除しました。使う前にもう一度登録してください。",
                "It was removed automatically because the receiver disconnected or reconnected, a second mic connected, or the PC woke from sleep. Register the mic again before you use it."
            ),
        );
    }
    state.seen_revocations = snapshot.binding_revocations;

    // 赤に入ったときの通知と、停止警告の通知が重ならないようにする。
    let red = snapshot.status.state == BridgeVisualState::StopUnconfirmedAlert;
    let warning_key = snapshot
        .guard_warning
        .as_ref()
        .filter(|warning| warning.active)
        .map(|warning| format!("{}@{}", warning.title(), warning.at_ms));
    if change.alert {
        state
            .tray
            .notify(&snapshot.status.headline_ja, &snapshot.status.next_press_ja);
    } else if !red && warning_key.is_some() && warning_key != state.last_warning_key {
        if let Some(warning) = &snapshot.guard_warning {
            state.tray.notify(&warning.title(), &warning.body());
        }
    }
    state.last_warning_key = warning_key;
}

/// 隠している間に残る wry の入れ物ウィンドウを破棄する。
///
/// wry は `build` で作ったコンテナ用の子ウィンドウを `WebView` の破棄では
/// 消さないため、作り直すたびに増えないようにする。
unsafe fn destroy_child_windows(hwnd: HWND) {
    loop {
        let child = GetWindow(hwnd, GW_CHILD);
        if child.0 == 0 || DestroyWindow(child).is_err() {
            break;
        }
    }
}

/// ウィンドウの表示状態に合わせて WebView2 を作る・破棄する。
///
/// 作成と破棄はメッセージを処理するため、状態を借用せずに行う。
unsafe fn sync_page(hwnd: HWND) {
    enum Job {
        Create(WebContext, ActionQueue),
        Destroy(Option<WebView>),
    }
    let visible = IsWindowVisible(hwnd).as_bool();
    let job = with_state(hwnd, |state| match state.page.sync(visible) {
        HostAction::Create => match state.context.take() {
            Some(context) => Some(Job::Create(context, Rc::clone(&state.queue))),
            None => {
                state.page.failed();
                None
            }
        },
        HostAction::Destroy => {
            // The window is hidden: the button that ends the adjustment of
            // the prompt goes with it.
            state.overlay.set_adjusting(false);
            state.last_json.clear();
            state.queue.borrow_mut().clear();
            Some(Job::Destroy(state.webview.take()))
        }
        HostAction::None => None,
    })
    .flatten();

    match job {
        Some(Job::Destroy(webview)) => {
            // ここで破棄すると msedgewebview2.exe が終了する。
            drop(webview);
            destroy_child_windows(hwnd);
        }
        Some(Job::Create(mut context, queue)) => {
            let created = create_webview(hwnd, &mut context, queue);
            let visible = IsWindowVisible(hwnd).as_bool();
            // 戻り値: (破棄する WebView, 失敗したので隠すか)
            let after = with_state(hwnd, |state| {
                state.context = Some(context);
                match created {
                    Ok(webview) => {
                        if state.page.created(visible) {
                            let _ = webview.focus();
                            state.webview = Some(webview);
                            (None, false)
                        } else {
                            (Some(webview), false)
                        }
                    }
                    Err(error) => {
                        state.page.failed();
                        state.tray.notify(
                            tr!("画面を開けませんでした", "Couldn't open the window"),
                            &trf!(
                                "トレイからもう一度開いてください。{error}",
                                "Open it again from the tray icon. {error}"
                            ),
                        );
                        (None, state.tray.is_added())
                    }
                }
            });
            if after.is_none() {
                // 作成中に終了した。WM_QUIT は作成の待ちループが消費するので送り直す。
                PostQuitMessage(0);
            }
            if let Some((discard, hide)) = after {
                if discard.is_some() || hide {
                    drop(discard);
                    destroy_child_windows(hwnd);
                }
                if hide {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            // 作成中に届いた画面の操作を処理する。
            let _ = PostMessageW(hwnd, WM_APP_ACTION, WPARAM(0), LPARAM(0));
        }
        None => {}
    }
}

/// 画面から届いた操作を 1 件処理する。戻り値が `true` なら終了する.
unsafe fn handle_action(hwnd: HWND, state: &mut UiState, json: &str) -> bool {
    let action = match bridge::parse_action(json) {
        Ok(action) => action,
        Err(message) => {
            toast(state, &message);
            return false;
        }
    };
    let Some(snapshot) = state.handle.as_ref().map(WorkerHandle::snapshot) else {
        return false;
    };
    match bridge::decide(action, &snapshot) {
        Ok(UiEffect::Command(command)) => {
            if !send_command(state, command) {
                toast(
                    state,
                    tr!(
                        "処理が混み合っています。もう一度操作してください",
                        "The app is busy. Try again"
                    ),
                );
            }
        }
        Ok(UiEffect::AdjustOverlay(enabled)) => {
            // Show the prompt as it is set now, also when the page asks
            // before the next snapshot arrives.
            sync_overlay(state, &snapshot);
            let adjusting = state.overlay.set_adjusting(enabled);
            overlay_adjusting(state, adjusting);
            if enabled && !adjusting {
                toast(
                    state,
                    tr!(
                        "画面の案内を表示している間は位置を調整できません",
                        "The prompt can't be moved while it is showing something"
                    ),
                );
            }
        }
        Ok(UiEffect::Resend) => {
            state.page.ready();
            state.last_json.clear();
            // A page that was reloaded knows nothing of an adjustment that
            // was going on: end it.
            state.overlay.set_adjusting(false);
            push_page(state, &snapshot);
            if let Some(tab) = state.pending_tab.take() {
                show_tab(state, tab);
            }
        }
        Ok(UiEffect::CopyLog) => {
            // デバイスのインスタンス ID 等は匿名化してからコピーする。
            let text = redact_text(&bridge::format_log_text(&snapshot.log));
            toast(
                state,
                if copy_to_clipboard(hwnd, &text) {
                    tr!("匿名化したログをコピーしました", "Anonymized log copied")
                } else {
                    tr!(
                        "コピーできませんでした。もう一度お試しください",
                        "Couldn't copy. Try again"
                    )
                },
            );
        }
        Ok(UiEffect::Exit) => return true,
        Err(message) => {
            toast(state, &message);
        }
    }
    false
}

/// 文字列をクリップボードへコピーする（ユーザー操作時のみ）.
unsafe fn copy_to_clipboard(owner: HWND, text: &str) -> bool {
    let units = wide(text);
    if OpenClipboard(owner).is_err() {
        return false;
    }
    let mut copied = false;
    if EmptyClipboard().is_ok() {
        if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) {
            let target = GlobalLock(memory).cast::<u16>();
            if !target.is_null() {
                ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
                let _ = GlobalUnlock(memory);
                // 成功するとメモリの所有権はシステムへ移る。
                copied = SetClipboardData(CF_UNICODETEXT_FORMAT, HANDLE(memory.0 as isize)).is_ok();
            }
            if !copied {
                let _ = GlobalFree(memory);
            }
        }
    }
    let _ = CloseClipboard();
    copied
}

/// 多重起動防止の名前付き Mutex を取得する.
///
/// すでに起動中なら `false` を返し、既存ウィンドウを前面に出す。取得した
/// ハンドルはプロセス終了まで保持する（OS が解放する）。
pub fn acquire_single_instance() -> bool {
    // SAFETY: 名前付き Mutex の作成と、自アプリのウィンドウの表示のみ。
    unsafe {
        let created = CreateMutexW(None, false, w!("Local\\SkydiveDotMicBridgeSingleInstance"));
        if created.is_err() || GetLastError() != ERROR_ALREADY_EXISTS {
            // 作成に失敗した場合も起動は妨げない。
            return true;
        }
        let existing = FindWindowW(WINDOW_CLASS, PCWSTR::null());
        if existing.0 != 0 {
            let _ = ShowWindow(existing, SW_SHOW);
            let _ = ShowWindow(existing, SW_RESTORE);
            let _ = SetForegroundWindow(existing);
        }
        false
    }
}

/// explorer 再起動時に届く `TaskbarCreated` メッセージ番号.
fn taskbar_created_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: メッセージ名の登録のみ。
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

/// HID デバイスの着脱通知を受け取る（プロセス終了まで有効）.
unsafe fn register_hid_notifications(hwnd: HWND) {
    let mut filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
        dbcc_reserved: 0,
        dbcc_classguid: HidD_GetHidGuid(),
        dbcc_name: [0],
    };
    let _ = RegisterDeviceNotificationW(
        HANDLE(hwnd.0),
        ptr::addr_of_mut!(filter).cast(),
        DEVICE_NOTIFY_WINDOW_HANDLE,
    );
}

/// 着脱通知の対象が DJI の HID インターフェースかどうか.
///
/// # Safety
/// `lparam` は `WM_DEVICECHANGE` が渡した値でなければならない。
unsafe fn is_dji_device_notice(lparam: LPARAM) -> bool {
    let notice = lparam.0 as *const DEV_BROADCAST_DEVICEINTERFACE_W;
    if notice.is_null() || (*notice).dbcc_devicetype != DBT_DEVTYP_DEVICEINTERFACE.0 {
        return false;
    }
    let name = ptr::addr_of!((*notice).dbcc_name).cast::<u16>();
    let offset = name as usize - notice as usize;
    let max = ((*notice).dbcc_size as usize).saturating_sub(offset) / 2;
    let mut len = 0usize;
    while len < max && *name.add(len) != 0 {
        len += 1;
    }
    is_dji_hid_path(&String::from_utf16_lossy(std::slice::from_raw_parts(
        name, len,
    )))
}

unsafe fn show_dashboard(hwnd: HWND) {
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
    let _ = SetForegroundWindow(hwnd);
    let _ = PostMessageW(hwnd, WM_APP_PAGE, WPARAM(0), LPARAM(0));
    with_state(hwnd, |state| {
        if let Some(webview) = &state.webview {
            let _ = webview.focus();
        }
    });
}

unsafe fn handle_tray_action(hwnd: HWND, action: TrayAction) {
    let command = match action {
        TrayAction::OpenDashboard => {
            show_dashboard(hwnd);
            return;
        }
        TrayAction::Exit => {
            let _ = DestroyWindow(hwnd);
            return;
        }
        TrayAction::ToggleDiagnosticMode => {
            show_dashboard(hwnd);
            with_state(hwnd, |state| show_tab(state, "diagnostics"));
            return;
        }
        TrayAction::SetButtonControl(enabled) => RuntimeCommand::SetReceiverButtonControl(enabled),
        TrayAction::ToggleDryRun => RuntimeCommand::ToggleDryRun,
        TrayAction::ExportDiagnostics => RuntimeCommand::ExportDiagnostics { destination: None },
        TrayAction::DismissWarning => RuntimeCommand::DismissGuardWarning,
    };
    with_state(hwnd, |state| send_command(state, command));
}

/// DPI と作業領域に合わせたウィンドウ外形サイズ（物理 px）.
fn outer_size(client: (i32, i32), dpi: u32) -> (i32, i32) {
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: scale(client.0, dpi),
        bottom: scale(client.1, dpi),
    };
    // SAFETY: 矩形の計算のみ。
    unsafe {
        let _ =
            AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, false, WS_EX_APPWINDOW, dpi);
    }
    (frame.right - frame.left, frame.bottom - frame.top)
}

unsafe fn work_area(hwnd: HWND) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    GetMonitorInfoW(monitor, &mut info)
        .as_bool()
        .then_some(info.rcWork)
}

/// 既定サイズを作業領域に収め、中央に配置する。
unsafe fn place_window(hwnd: HWND) {
    let dpi = GetDpiForWindow(hwnd).max(96);
    let Some(work) = work_area(hwnd) else {
        return;
    };
    let (outer_w, outer_h) = outer_size(DEFAULT_SIZE, dpi);
    let width = outer_w.min(work.right - work.left);
    let height = outer_h.min(work.bottom - work.top);
    let _ = SetWindowPos(
        hwnd,
        HWND::default(),
        work.left + (work.right - work.left - width) / 2,
        work.top + (work.bottom - work.top - height) / 3,
        width,
        height,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_REFRESH => {
            with_state(hwnd, |state| refresh(state));
            LRESULT(0)
        }
        WM_APP_ACTION => {
            let exit = with_state(hwnd, |state| loop {
                // 作成中の操作はキューに残し、作成後に処理する。
                if state.page.phase() == PagePhase::Creating {
                    break false;
                }
                let next = state.queue.borrow_mut().pop_front();
                match next {
                    Some(json) if handle_action(hwnd, state, &json) => break true,
                    Some(_) => {}
                    None => break false,
                }
            });
            // 状態の借用を終えてから破棄する（WM_DESTROY で状態を解放するため）。
            if exit == Some(true) {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        crate::tray::WM_TRAYICON => {
            let mouse = (lparam.0 as u32) & 0xFFFF;
            match mouse {
                0x0205 | 0x007B => {
                    // WM_RBUTTONUP / WM_CONTEXTMENU
                    // メニュー表示中は本関数が再入するため、状態の借用を
                    // 終えてから表示する。
                    let snapshot = with_state(hwnd, |state| {
                        state.handle.as_ref().map(WorkerHandle::snapshot)
                    })
                    .flatten();
                    let action = snapshot.and_then(|snapshot| show_menu(hwnd, &snapshot));
                    if let Some(action) = action {
                        handle_tray_action(hwnd, action);
                    }
                }
                0x0203 => show_dashboard(hwnd), // WM_LBUTTONDBLCLK
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_PAGE => {
            sync_page(hwnd);
            LRESULT(0)
        }
        WM_OVERLAY_MOVED => {
            // The prompt was dragged to a new place: save it.
            let place = OverlayChange::Place {
                x: u16::try_from(wparam.0).unwrap_or(u16::MAX),
                y: u16::try_from(lparam.0).unwrap_or(u16::MAX),
            };
            with_state(hwnd, |state| {
                send_command(state, RuntimeCommand::UpdateOverlay(place));
            });
            LRESULT(0)
        }
        WM_OVERLAY_SCALED => {
            // The wheel resized the prompt and came to rest: save the size.
            let scale = OverlayChange::Scale(u16::try_from(wparam.0).unwrap_or(u16::MAX));
            with_state(hwnd, |state| {
                send_command(state, RuntimeCommand::UpdateOverlay(scale));
            });
            LRESULT(0)
        }
        WM_OVERLAY_ADJUST_ENDED => {
            with_state(hwnd, |state| overlay_adjusting(state, false));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == BLINK_TIMER => {
            with_state(hwnd, |state| match state.visual.blink() {
                Some(icon) => state.tray.set_icon(icon),
                None => {
                    let _ = KillTimer(hwnd, BLINK_TIMER);
                }
            });
            LRESULT(0)
        }
        WM_SHOWWINDOW => {
            // 別プロセス（2 つ目の起動）からの表示もここを通る。表示状態が
            // 確定してから WebView2 を作る・破棄する。
            let _ = PostMessageW(hwnd, WM_APP_PAGE, WPARAM(0), LPARAM(0));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SETFOCUS => {
            with_state(hwnd, |state| {
                if let Some(webview) = &state.webview {
                    let _ = webview.focus();
                }
            });
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = lparam.0 as *mut MINMAXINFO;
            if !info.is_null() {
                let (mut width, mut height) = outer_size(MIN_SIZE, GetDpiForWindow(hwnd).max(96));
                if let Some(work) = work_area(hwnd) {
                    width = width.min(work.right - work.left);
                    height = height.min(work.bottom - work.top);
                }
                (*info).ptMinTrackSize.x = width;
                (*info).ptMinTrackSize.y = height;
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let event = wparam.0 as u32;
            if event == PBT_APMSUSPEND {
                with_state(hwnd, |state| {
                    send_command(state, RuntimeCommand::PowerSuspend);
                });
            } else if event == PBT_APMRESUMEAUTOMATIC {
                with_state(hwnd, |state| {
                    send_command(state, RuntimeCommand::PowerResume);
                });
            }
            LRESULT(1)
        }
        WM_DEVICECHANGE => {
            let event = wparam.0 as u32;
            if (event == DBT_DEVICEARRIVAL || event == DBT_DEVICEREMOVECOMPLETE)
                && is_dji_device_notice(lparam)
            {
                with_state(hwnd, |state| {
                    send_command(state, RuntimeCommand::DeviceChanged);
                });
            }
            LRESULT(1)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                // ログオフ・電源断の前に Listen-Guard の停止と設定保存を終える。
                let handle = with_state(hwnd, |state| state.handle.take()).flatten();
                if let Some(handle) = handle {
                    handle.shutdown();
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let rect = *suggested;
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // × ボタンはトレイへ最小化（終了はトレイメニューまたは「安全終了」）。
            // トレイアイコンがないときは隠さない（戻れなくなるため）。
            let in_tray = with_state(hwnd, |state| state.tray.is_added()).unwrap_or(false);
            if in_tray {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, BLINK_TIMER);
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiState;
            if !raw.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(raw));
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            if msg != 0 && msg == taskbar_created_message() {
                with_state(hwnd, |state| state.tray.add());
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

unsafe fn register_main_class(hinst: HINSTANCE) -> Result<(), String> {
    let (r, g, b) = CANVAS_RGB;
    let canvas = COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: WNDCLASS_STYLES(CS_HREDRAW.0 | CS_VREDRAW.0),
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: window_icon(),
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        // ブラシはウィンドウクラスが所有し、プロセス終了まで有効。
        hbrBackground: CreateSolidBrush(canvas),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: WINDOW_CLASS,
        hIconSm: window_icon(),
    };
    let atom = RegisterClassExW(&wc);
    if atom == 0 {
        let err = GetLastError();
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("RegisterClassExW failed: {err:?}"));
        }
    }
    Ok(())
}

/// 自作アイコン（作れない場合は OS の既定アイコン）。
unsafe fn window_icon() -> HICON {
    crate::icon::app_icon().unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default())
}

/// タイトルバーを明るい配色にする（画面が明るい配色なので、Windows がダークモードでも
/// そろえる。非対応の OS では無視される）。
unsafe fn use_light_title_bar(hwnd: HWND) {
    let dark = BOOL(0);
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        ptr::addr_of!(dark).cast(),
        std::mem::size_of::<BOOL>() as u32,
    );
}

/// WebView2 のユーザーデータ置き場（実行フォルダには作らない）。
fn webview_data_dir() -> PathBuf {
    storage::default_app_dir().join("WebView2")
}

/// ダッシュボードウィンドウを作成し、ワーカーを起動してメッセージループを回す.
///
/// `start_worker` には、ウィンドウ生成後に更新通知用コールバックを渡して
/// ワーカーを起動するクロージャを指定する。画面（WebView2）を作れなかった
/// 場合はワーカーを起動せずにエラーを返す。関数が `Ok(())` で戻った時点で、
/// トレイアイコンの削除とワーカーの安全終了（Listen-Guard への通知）が完了
/// している。
pub fn run<F>(start_worker: F) -> Result<(), String>
where
    F: FnOnce(UpdateNotifier) -> WorkerHandle,
{
    enable_per_monitor_dpi_awareness();
    // SAFETY: 自スレッドのメッセージループと自ウィンドウの状態のみを扱う。
    unsafe {
        let module = GetModuleHandleW(None).map_err(|err| format!("GetModuleHandleW: {err}"))?;
        let hinst = HINSTANCE(module.0);
        register_main_class(hinst)?;
        let overlay = crate::overlay::OverlayWindow::new(hinst).map_err(|error| {
            trf!(
                "画面の案内のウィンドウを作成できません: {error}",
                "Couldn't create the on-screen prompt window: {error}"
            )
        })?;

        let (outer_w, outer_h) = outer_size(DEFAULT_SIZE, GetDpiForSystem().max(96));
        let title_w = wide(&format!("{APP_TITLE} v{APP_VERSION}"));
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            WINDOW_CLASS,
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            0,
            0,
            outer_w,
            outer_h,
            None,
            None,
            hinst,
            None,
        );
        if hwnd.0 == 0 {
            return Err(format!("CreateWindowExW failed: {:?}", GetLastError()));
        }
        use_light_title_bar(hwnd);
        place_window(hwnd);

        let queue = ActionQueue::default();
        let mut context = WebContext::new(Some(webview_data_dir()));
        let webview = match create_webview(hwnd, &mut context, Rc::clone(&queue)) {
            Ok(webview) => webview,
            Err(error) => {
                let message = trf!(
                    "画面を作成できませんでした。Microsoft Edge WebView2 Runtime を確認してください。\n{error}",
                    "Couldn't create the window. Check that Microsoft Edge WebView2 Runtime is installed.\n{error}"
                );
                // 生成の失敗で終了要求が残っていると、ダイアログが即座に閉じる。
                let mut quit = MSG::default();
                while PeekMessageW(&mut quit, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
                let _ = DestroyWindow(hwnd);
                while PeekMessageW(&mut quit, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
                show_message(HWND::default(), APP_TITLE, &message);
                return Err(message);
            }
        };

        let state = Box::new(UiState {
            hwnd,
            overlay,
            handle: None,
            tray: TrayIcon::new(hwnd),
            visual: TrayVisual::default(),
            queue,
            page: PageHost::loading(),
            webview: Some(webview),
            context: Some(context),
            last_json: String::new(),
            pending_tab: None,
            last_warning_key: None,
            seen_revocations: 0,
            refocus: RefocusLatch::default(),
            language: None,
        });
        state.overlay.set_owner(hwnd);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        register_hid_notifications(hwnd);
        let _ = taskbar_created_message();

        let hwnd_raw = hwnd.0;
        let notifier: UpdateNotifier = Box::new(move || {
            // SAFETY: HWND はアプリ終了まで有効なトップレベルウィンドウ。
            let _ = PostMessageW(HWND(hwnd_raw), WM_APP_REFRESH, WPARAM(0), LPARAM(0));
        });
        let handle = start_worker(notifier);
        with_state(hwnd, |state| {
            state.handle = Some(handle);
            refresh(state);
        });
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(hwnd);
        // 画面の読み込み完了が状態の設定前に届いていた場合を処理する。
        let _ = PostMessageW(hwnd, WM_APP_ACTION, WPARAM(0), LPARAM(0));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_follows_dpi() {
        assert_eq!(scale(100, 96), 100);
        assert_eq!(scale(100, 192), 200);
        assert_eq!(scale(100, 144), 150);
        assert_eq!(scale(0, 96), 0);
    }

    #[test]
    fn window_fits_full_hd_work_area_up_to_150_percent() {
        // 1920x1080 からタスクバー（48 論理 px）を除いた作業領域。既定サイズは
        // 150% まで縮めずに入る（ホームをスクロールなしで出せる）。
        for dpi in [96, 120, 144] {
            let (width, height) = outer_size(DEFAULT_SIZE, dpi);
            assert!(width <= 1920, "dpi {dpi}: {width}");
            assert!(height <= 1080 - scale(48, dpi), "dpi {dpi}: {height}");
        }
    }

    #[test]
    fn clamped_window_still_fits_the_home_screen_at_175_percent() {
        // 175% では既定サイズが作業領域を超えるので `place_window` が縮める。縮めた後の
        // クライアント領域が、ホームをスクロールなしで出せる高さ（529 論理 px。
        // レイアウトの確認で使った値）を下回らないこと。
        let dpi = 168;
        let work_height = 1080 - scale(48, dpi);
        let (_, outer) = outer_size(DEFAULT_SIZE, dpi);
        assert!(outer > work_height, "175% is expected to need clamping");
        let frame = outer - scale(DEFAULT_SIZE.1, dpi);
        let client_logical = (work_height - frame) * 96 / dpi as i32;
        assert!(client_logical >= 529, "{client_logical}");
        assert!(MIN_SIZE.0 <= DEFAULT_SIZE.0 && MIN_SIZE.1 <= DEFAULT_SIZE.1);
    }

    #[test]
    fn only_the_embedded_page_may_load() {
        assert!(is_internal_url("about:blank"));
        assert!(is_internal_url("data:text/html;charset=utf-8,x"));
        for url in [
            "https://example.com/",
            "file:///C:/x.html",
            "data:image/png,x",
        ] {
            assert!(!is_internal_url(url), "{url}");
        }
    }
}
