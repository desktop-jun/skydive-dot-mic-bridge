//! Skydive Mic Bridge の Windows 11 軽量トレイ常駐アプリ.
//!
//! 本体は Rust + ネイティブ Win32、画面は Windows 標準の WebView2 へ埋め込みの
//! HTML を表示する（Node / Electron は使わず、ページは外部の何も読み込まない。
//! WebView2 Runtime 自体の通信は未確認）。起動・終了・操作の ON/OFF 時に DJI 機器設定、Windows ドライバー、
//! Windows オーディオ設定・既定マイクを一切変更しない。

#![warn(missing_docs)]

pub mod autostart;
pub mod bridge;
mod locale;
pub mod model;
pub mod runtime;
pub mod shell_state;
pub mod storage;
#[cfg(windows)]
pub mod wiring;

#[cfg(windows)]
mod icon;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod ui;

#[cfg(windows)]
pub mod volume_hook;

/// アプリの表示名.
pub const APP_TITLE: &str = "Skydive Mic Bridge";

/// バージョン文字列（Cargo.toml の version）.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Translate an application message for the current Windows display language.
pub fn display_message(source: &str) -> String {
    locale::Language::current().message(source)
}
