//! アプリ稼働中だけ有効な DJI 由来 `VK_VOLUME_UP` (0xAF) の安全抑止フック.
//!
//! - 「下ボタンで操作する」（受信機接続済み＋操作 ON。最初から ON）で
//!   押下が有効に処理される構成、かつ実機ライブアダプタ稼働中のときだけ、
//!   専用スレッドのメッセージループ上で
//!   `SetWindowsHookExW(WH_KEYBOARD_LL, ...)` を設置する。音量アップ抑止は
//!   設定項目ではなく、操作可能な間だけ自動で有効になる。
//! - コールバックは `VK_VOLUME_UP` のキー押下以外を即座に `CallNextHookEx` へ
//!   素通しする。判定は [`VolumeSuppressionGate`] のロックフリーな原子的状態
//!   だけで行い、ロック・ブロッキング・遅延は一切入れない。
//! - 抑止するのは、HID COL01 の `06 01` 読み取り直後に 1 パルス分だけ武装した
//!   ゲートを 1 回だけ消費できた場合に限る。通常モードの TX や他社キーボードの
//!   音量＋キーはゲートが非武装のため必ず素通しされる。
//! - 「下ボタンで操作する」の OFF・受信機の切断・アプリ終了
//!   （[`Drop`]）時は必ず
//!   `UnhookWindowsHookEx` を呼び、専用スレッドを終了させて完全解放する。

use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use smb_core::volume_suppression::{VolumeSuppressionGate, DEFAULT_LL_WAIT_FOR_HID_MS};
use smb_core::{tr, trf};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG,
    PM_NOREMOVE, WH_KEYBOARD_LL,
};

/// `HC_ACTION`（フックに渡される通常のアクションコード）。
const HC_ACTION_CODE: i32 = 0;
/// `WM_KEYDOWN`（キー押下メッセージ）。
const WM_KEYDOWN_CODE: usize = 0x0100;
/// `WM_SYSKEYDOWN`（Alt 押下中などのキー押下メッセージ）。
const WM_SYSKEYDOWN_CODE: usize = 0x0104;
/// `WM_QUIT`（専用スレッドのメッセージループを抜けるための投稿）。
const WM_QUIT_CODE: u32 = 0x0012;
/// `VK_VOLUME_UP`（Windows の音量＋仮想キーコード）。
const VK_VOLUME_UP_CODE: u32 = 0xAF;

/// フックコールバックから参照する単一のゲート.
///
/// 実機ライブ起動はプロセスにつき 1 回で、OFF→ON の切り替えで
/// フックを設置し直しても同じ `Arc<VolumeSuppressionGate>` を使い回す。
/// ゲートは `OnceLock` で 1 度だけ設定し、コールバック側はロックフリーに読む。
static HOOK_GATE: OnceLock<Arc<VolumeSuppressionGate>> = OnceLock::new();

/// 低レベルキーボードフックのコールバック.
///
/// `VK_VOLUME_UP` のキー押下 (`WM_KEYDOWN`) 以外は無条件で `CallNextHookEx`
/// へ渡す。`VK_VOLUME_UP` でも、抑止ゲートが武装中かつ有効窓内で 1 回だけ
/// 消費できたときだけ `LRESULT(1)` を返して Windows の音量処理を止める。
/// キーアップや 2 回目以降の押下はゲートが既に非武装なので素通しされる。
unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION_CODE && (wparam.0 == WM_KEYDOWN_CODE || wparam.0 == WM_SYSKEYDOWN_CODE) {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if info.vkCode == VK_VOLUME_UP_CODE {
            if let Some(gate) = HOOK_GATE.get() {
                if gate.should_suppress_volume_up_waiting(Duration::from_millis(
                    DEFAULT_LL_WAIT_FOR_HID_MS,
                )) {
                    // 1 パルスにつき 1 回だけ抑止する。Windows の既定音量処理へ
                    // 渡さないが、キーアップは通常どおり素通しされる。
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// 専用スレッド上で動く `WH_KEYBOARD_LL` フックのハンドル.
///
/// [`Drop`] で必ず `UnhookWindowsHookEx` を実行し、専用スレッドを終了させる。
pub struct VolumeUpHook {
    thread_id: Option<u32>,
    join: Option<JoinHandle<()>>,
}

impl VolumeUpHook {
    /// フックを設置する専用スレッドを起動する.
    ///
    /// 失敗した場合はフックを張らずにエラー文字列を返す（副作用を残さない）。
    pub fn start(gate: Arc<VolumeSuppressionGate>) -> Result<Self, String> {
        if let Err(new_gate) = HOOK_GATE.set(gate) {
            let Some(existing) = HOOK_GATE.get() else {
                return Err(tr!(
                    "音量＋抑止ゲートを初期化できません",
                    "Couldn't initialize the Volume Up suppression gate"
                )
                .to_string());
            };
            if !Arc::ptr_eq(existing, &new_gate) {
                return Err(
                    tr!("音量＋抑止フックは別のゲートで既に初期化済みのため設置できません", "Couldn't install the Volume Up suppression hook: it was already initialized with another gate").to_string(),
                );
            }
        }

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);
        let join = thread::Builder::new()
            .name("smb-volume-hook".to_string())
            .spawn(move || run_hook_thread(ready_tx))
            .map_err(|err| {
                trf!(
                    "音量＋抑止フックのスレッドを起動できません: {err}",
                    "Couldn't start the Volume Up suppression hook thread: {err}"
                )
            })?;

        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id: Some(thread_id),
                join: Some(join),
            }),
            Ok(Err(message)) => {
                let _ = join.join();
                Err(message)
            }
            Err(_) => {
                let _ = join.join();
                Err(tr!(
                    "音量＋抑止フックのスレッドが初期化前に終了しました",
                    "The Volume Up suppression hook thread exited before it was initialized"
                )
                .to_string())
            }
        }
    }

    /// フックを解除し、専用スレッドの終了を待つ.
    ///
    /// 二重呼び出しや、まだ何も設置されていない場合は何もしない。
    pub fn stop(&mut self) {
        if let Some(thread_id) = self.thread_id.take() {
            // SAFETY: thread_id は設置済み専用スレッドのもので、同スレッドの
            // メッセージキューは初期化完了前に作成済み。
            unsafe {
                let _ = PostThreadMessageW(thread_id, WM_QUIT_CODE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for VolumeUpHook {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 専用スレッド本体: フックを設置し、メッセージループを回して解除する.
fn run_hook_thread(ready: mpsc::SyncSender<Result<u32, String>>) {
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(module) => HINSTANCE(module.0),
        Err(err) => {
            let _ = ready.send(Err(trf!(
                "GetModuleHandleW に失敗しました: {err}",
                "GetModuleHandleW failed: {err}"
            )));
            return;
        }
    };

    // メッセージキューを確実に作ってからフックを設置する（停止時の
    // PostThreadMessageW(WM_QUIT) が確実に届くようにするため）。
    let mut msg = MSG::default();
    let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };

    // SAFETY: コールバックはプロセス内の関数ポインタで、モジュールハンドルは
    // このプロセスのもの。dwThreadId = 0 で全スレッド対象の低レベルフックと
    // なり、コールバックはこの専用スレッドのメッセージループ上で呼ばれる。
    let hook: HHOOK =
        match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hinst, 0) } {
            Ok(hook) => hook,
            Err(err) => {
                let _ = ready.send(Err(trf!(
                    "SetWindowsHookExW(WH_KEYBOARD_LL) に失敗しました: {err}",
                    "SetWindowsHookExW(WH_KEYBOARD_LL) failed: {err}"
                )));
                return;
            }
        };

    let thread_id = unsafe { GetCurrentThreadId() };
    if ready.send(Ok(thread_id)).is_err() {
        // 呼び出し側が既に消えている場合は、フックを残さず終了する。
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
        return;
    }

    loop {
        // SAFETY: 専用スレッドのメッセージループ。WM_QUIT を受け取ると 0、
        // エラー時は -1 を返すため、0 以下で抜ける。フックコールバックも
        // この待機中に配送される。
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // スレッド終了時は必ずフックを解除する。
    // SAFETY: SetWindowsHookExW で得た自身のフックハンドルを 1 回だけ解除する。
    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
}
