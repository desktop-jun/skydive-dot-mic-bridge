//! Skydive Mic Bridge の Windows 11 軽量トレイ常駐アプリ（エントリポイント）.
//!
//! - 引数なし: トレイ常駐ダッシュボード（GUI）を起動する.
//! - `--self-check`: GUI ループに入らず「設定初期化 → 読み取り専用プローブ →
//!   スナップショット構築 → 安全終了パス（Listen-Guard への通知）」を実行し、
//!   すべて成功すれば終了コード 0 を返すスモークテストモード.
//! - `--help` / `--version`: 使い方を表示する.
//! - `--skydive-helper`（内部用）: 自分自身を Skydive 操作専用の裏方モードとして
//!   起動する（「Skydive に接続…」から昇格起動される）。単一インスタンス判定・
//!   GUI・WebView2・HID・設定読込は一切行わず、名前付きパイプで親の
//!   `smb-app.exe` とだけつながる.
//!
//! どのモードでも DJI 機器設定・Windows ドライバー・Windows オーディオ設定・
//! 既定マイクを変更しない。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![warn(missing_docs)]

use std::process::ExitCode;

use smb_app::display_message;
use smb_app::storage;
use smb_app::{APP_TITLE, APP_VERSION};

const HELP_TEXT: &str = "\
Skydive Mic Bridge - Windows 11 軽量トレイ常駐アプリ

使い方:
  smb-app                 トレイ常駐ダッシュボードを起動します
  smb-app --self-check    GUI を表示せず、設定初期化・読み取り専用スナップショット
                          構築・安全終了パスだけを実行して終了します（exit 0）
  smb-app --help          このヘルプを表示します
  smb-app --version       バージョンを表示します

（--skydive-helper は内部用です。通常は使いません。）

安全上の約束:
  - 起動・終了・操作の ON/OFF のいずれでも DJI 機器設定、Windows ドライバー、
    Windows オーディオ設定・既定マイクを変更しません。
  - Windows 起動時の自動起動は初期 OFF です。ユーザーが ON にした時だけ
    HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run を更新します。
  - 未確認の機能は「動作済み」と表示せず、CapabilityMatrix に従って
    未確認・未バインド・状態不明をそのまま表示します。
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 昇格した裏方モードは、単一インスタンス判定・GUI・WebView2・HID・設定読込より
    // 前に処理してすぐ抜ける（引数の形は `--skydive-helper --pipe <name>
    // --parent-pid <pid> --token <token>` の 1 通りだけ）.
    if args.first().map(String::as_str) == Some(smb_skydive::helper_backend::SELF_HELPER_FLAG) {
        return run_embedded_helper(&args[1..]);
    }
    match args.first().map(String::as_str) {
        None => run_gui(),
        Some("--self-check") => {
            attach_parent_console();
            run_self_check()
        }
        Some("--help") | Some("-h") => {
            attach_parent_console();
            print!("{}", display_message(HELP_TEXT));
            ExitCode::SUCCESS
        }
        Some("--version") | Some("-V") => {
            attach_parent_console();
            println!("{APP_TITLE} {APP_VERSION}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            attach_parent_console();
            eprintln!("{} {other}", display_message("不明な引数です:"));
            eprint!("{}", display_message(HELP_TEXT));
            ExitCode::from(2)
        }
    }
}

/// `--skydive-helper`: 自分自身を Skydive 操作の裏方（昇格）モードで動かす.
///
/// ここでは単一インスタンス判定・GUI・WebView2・HID・設定読込を行わない。
/// 受け付けるのは `--pipe <name> --parent-pid <pid> --token <hex>` の 3 つだけで、
/// 未知の引数・欠落・重複はその場で exit 2 にする。パイプ名とトークンは
/// 標準出力・標準エラー・ログのどこにも出さない。
///
/// 終了コード: 0 正常 / 2 引数不正 / 4 接続相手（親プロセス・同一ユーザー・
/// トークン）の確認に失敗 / 5 それ以外の失敗.
#[cfg(windows)]
fn clear_app_starting_cursor() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, PostQuitMessage, MSG};

    // `#![windows_subsystem = "windows"]` の実行ファイルを ShellExecuteExW で
    // 起動すると、Windows は GetMessage が呼ばれるまで最大 5〜7 秒間「砂時計
    // （AppStarting）」カーソルを出し続ける。裏方モードはウィンドウを作らないため、
    // PostQuitMessage(0) + GetMessageW で即座に起動完了（input-idle）を通知する。
    let mut msg = MSG::default();
    unsafe {
        PostQuitMessage(0);
        let _ = GetMessageW(&mut msg, HWND(0), 0, 0);
    }
}

#[cfg(windows)]
fn run_embedded_helper(args: &[String]) -> ExitCode {
    use smb_skydive_helper::cli::{parse, Command};

    clear_app_starting_cursor();

    let mut full: Vec<String> = Vec::with_capacity(args.len() + 1);
    full.push("serve-pipe".to_string());
    full.extend_from_slice(args);
    let (pipe, parent_pid, token) = match parse(&full) {
        Ok(Command::ServePipe {
            pipe,
            parent_pid,
            token,
        }) => (pipe, parent_pid, token),
        // エラー文面はそのまま出さない（引数にトークンが紛れていても表示しない）.
        _ => {
            attach_parent_console();
            let msg = "--skydive-helper: 引数が正しくありません";
            eprintln!("{}", display_message(msg));
            return ExitCode::from(2);
        }
    };
    serve_embedded_helper(&pipe, parent_pid, &token)
}

/// 裏方モードの本体: 読み取り専用の UIA リーダーを作り、名前付きパイプの
/// サーバーループ（`ping` / `snapshot` / `invoke` / `shutdown` の 4 コマンドだけ）を回す.
#[cfg(windows)]
fn serve_embedded_helper(pipe: &str, parent_pid: u32, token: &str) -> ExitCode {
    let ui = match smb_skydive::uia::WindowsSkydiveUia::new() {
        Ok(ui) => ui,
        Err(_) => {
            attach_parent_console();
            let msg = "--skydive-helper: Skydive の画面を読み取る準備ができませんでした";
            eprintln!("{}", display_message(msg));
            return ExitCode::from(5);
        }
    };
    match smb_skydive_helper::serve_pipe::serve(pipe, parent_pid, token, &ui) {
        Ok(_) => ExitCode::SUCCESS,
        Err(smb_skydive::HelperIpcError::Rejected(_)) => {
            attach_parent_console();
            let msg = "--skydive-helper: 接続相手の確認に失敗しました";
            eprintln!("{}", display_message(msg));
            ExitCode::from(4)
        }
        Err(_) => {
            attach_parent_console();
            let msg = "--skydive-helper: アプリとの接続を確立できませんでした";
            eprintln!("{}", display_message(msg));
            ExitCode::from(5)
        }
    }
}

/// `--skydive-helper`（Windows 以外では使えない内部モード）.
#[cfg(not(windows))]
fn run_embedded_helper(_args: &[String]) -> ExitCode {
    ExitCode::from(2)
}

/// コンソールから直接起動された場合に、親プロセスのコンソールへ出力を接続する.
#[cfg(windows)]
fn attach_parent_console() {
    // SAFETY: 親プロセスのコンソールへのアタッチのみ。失敗しても出力先が
    // リダイレクトされていればそのまま stdout/stderr へ書ける。
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(
            windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
}

/// GUI（トレイ常駐ダッシュボード）を起動する.
fn run_gui() -> ExitCode {
    // 2 つ目の起動は既存のダッシュボードを前面に出して正常終了する。
    if !smb_app::ui::acquire_single_instance() {
        return ExitCode::SUCCESS;
    }
    let setup = match smb_app::wiring::prepare_gui() {
        Ok(setup) => setup,
        Err(message) => {
            return fail(&format!("起動の準備に失敗しました: {message}"));
        }
    };
    let result = smb_app::ui::run(move |notifier| {
        smb_app::wiring::spawn_gui_worker_live(setup, Some(notifier))
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&format!("GUI の起動に失敗しました: {message}")),
    }
}

/// `--self-check` スモークテストモード.
///
/// 実設定は読み取り専用で読み込み、ワーカーが設定を保存する先は一時ファイルに
/// 差し替える（ユーザーの設定ファイル・レジストリ・機器は変更しない）。
fn run_self_check() -> ExitCode {
    match self_check() {
        Ok(()) => {
            println!("self-check: PASS (exit 0)");
            ExitCode::SUCCESS
        }
        Err(message) => {
            println!("self-check: FAIL: {}", display_message(&message));
            ExitCode::from(1)
        }
    }
}

fn self_check() -> Result<(), String> {
    println!("{APP_TITLE} v{APP_VERSION} self-check (read-only smoke test)");

    // 1. 設定初期化（読み取り専用）.
    let real_path = storage::default_config_path();
    let loaded = storage::load_config(&real_path);
    println!("[1] config: {}", real_path.display());
    match &loaded.status {
        smb_app::storage::LoadStatus::Loaded => println!("    status: Loaded"),
        smb_app::storage::LoadStatus::Missing => {
            println!("    status: Missing (safe defaults, autostart OFF, Ctrl+Shift+Space)")
        }
        smb_app::storage::LoadStatus::Recovered { reason } => {
            println!("    status: Recovered (using safe defaults: {reason})")
        }
    }
    let config = loaded.config;
    let temp_path =
        std::env::temp_dir().join(format!("smb-app-selfcheck-{}.json", std::process::id()));
    println!(
        "    double_tap_window_ms={} skydive_launch_shortcut={}",
        config.effective_double_tap_window_ms(),
        config
            .skydive_launch_shortcut
            .as_deref()
            .unwrap_or("(not set)")
    );
    println!("    autostart: OFF by default (HKCU Run requires opt-in)");
    // 保存先は一時ファイルに差し替える（実設定ファイルは書き換えない）.
    let _ = std::fs::remove_file(&temp_path);

    // 2. 自動起動状態の読み取り（書き込みなし）.
    let setup = smb_app::wiring::prepare_gui()?;
    let autostart_before = setup.autostart_enabled;
    println!(
        "[2] HKCU Run auto-start (read-only): {} (unchanged)",
        if autostart_before { "ON" } else { "OFF" }
    );

    // 3. ワーカー起動（読み取り専用プローブ・ドライバー変更なし）.
    let self_check_setup = smb_app::wiring::GuiSetup {
        config_path: temp_path.clone(),
        ..setup
    };
    println!("[3] worker start (MockReceiverAdapter + DryRun Skydive controller, read-only probe)");
    let handle = smb_app::wiring::spawn_gui_worker(self_check_setup, None);

    // 4. スナップショット構築.
    let snapshot = handle.snapshot();
    println!("[4] snapshot:");
    println!(
        "    dry_run={} diagnostic_mode={:?} button_control={} (consent={})",
        snapshot.dry_run,
        snapshot.diagnostic_mode,
        snapshot.consent.button_control,
        snapshot.consent.has_consent
    );
    let receiver = display_message(&snapshot.rx.summary_line());
    println!("    rx: {receiver}");
    println!(
        "    audio_path(observed={}): {}",
        snapshot.audio_path.observed,
        display_message(snapshot.audio_path.headline())
    );
    println!("    tx_cards: {}", snapshot.tx_cards.len());
    for card in &snapshot.tx_cards {
        println!("      - {}", display_message(&card.summary_line()));
    }
    println!("    capabilities: {}", snapshot.capabilities.len());
    let detection = display_message(&snapshot.detection.summary_line());
    println!("    detection: {detection}");
    let skydive = display_message(&snapshot.skydive.summary_line());
    println!("    skydive: {skydive}");
    let helper = display_message(&snapshot.skydive_helper.summary_line());
    println!("    {helper}");
    let mic = display_message(&snapshot.skydive_mic_text());
    println!("    {mic}");
    println!(
        "    skydive_permission_required={} helper_connected={}",
        snapshot.skydive_permission_required,
        snapshot.skydive_helper.is_connected()
    );
    // self-check はヘルパーを有効化しない（UAC を出さず、ヘルパーを起動しない）。
    if snapshot.skydive_helper.is_connected() {
        return Err(
            "self-check 中に Skydive 操作ヘルパーが接続されました（self-check は有効化しません）"
                .to_string(),
        );
    }
    println!("    log entries: {}", snapshot.log.len());
    if snapshot.log.is_empty() {
        return Err("スナップショットのログが空です".to_string());
    }

    // 5. 安全終了パス（Listen-Guard への停止通知 → ワーカー終了待ち）.
    println!("[5] safe shutdown (Listen-Guard notification, app-owned listening only)");
    handle.shutdown();

    // 6. 自動起動状態が変わっていないことを確認（読み取りのみ）.
    let after = smb_app::wiring::prepare_gui()?.autostart_enabled;
    println!(
        "[6] HKCU Run auto-start after: {} (matches initial state: {})",
        if after { "ON" } else { "OFF" },
        after == autostart_before
    );
    if after != autostart_before {
        return Err("自動起動の状態が変化しました（書き込まれるべきではありません）".to_string());
    }

    let _ = std::fs::remove_file(&temp_path);
    println!("self-check: all steps completed");
    Ok(())
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{}", display_message(message));
    ExitCode::from(1)
}
