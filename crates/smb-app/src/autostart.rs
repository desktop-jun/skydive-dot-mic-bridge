//! Windows 自動起動（`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`）の抽象化.
//!
//! 初期状態は **OFF**。ユーザーが明示的に ON を指示したときだけ `Run` 値
//! [`VALUE_NAME`] を書き込み、OFF で削除する。アプリの起動・終了・操作の ON/OFF で
//! 自動的にレジストリを変更することはない。単体テストと `--self-check` は
//! 実レジストリに触れず、[`AutoStartBackend`] のモック実装を使う。

use std::fmt;

use smb_core::{tr, trf};

/// 自動起動の登録先キー（HKCU 相対）。
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// 自動起動の値名。
pub const VALUE_NAME: &str = "SkydiveDotMicBridge";

/// 自動起動バックエンドのエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoStartError {
    /// 詳細メッセージ。
    pub detail: String,
}

impl AutoStartError {
    /// 詳細メッセージから作る。
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

impl fmt::Display for AutoStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&trf!(
            "自動起動の設定エラー: {}",
            "Start with Windows error: {}",
            self.detail
        ))
    }
}

impl std::error::Error for AutoStartError {}

/// 自動起動の読み書きバックエンド。
pub trait AutoStartBackend {
    /// 現在有効か（レジストリ値を読み取るだけ。書き込まない）。
    fn is_enabled(&self) -> Result<bool, AutoStartError>;
    /// 有効/無効を設定する。`false` のときは登録を削除する。
    fn set_enabled(&mut self, enabled: bool) -> Result<(), AutoStartError>;
}

/// 実行ファイルの表示パスを `Run` 値用のコマンド文字列に整形する。
///
/// パスに空白が含まれていても動くよう、必ず二重引用符で囲む。既に引用符で
/// 囲まれている場合はそのまま返す。
pub fn format_run_command(exe_display: &str) -> String {
    let trimmed = exe_display.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed.to_string()
    } else {
        format!("\"{trimmed}\"")
    }
}

/// メモリ上だけで状態を持つ [`AutoStartBackend`]。テストと `--self-check` 用。
/// 実レジストリには一切触れない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InMemoryAutoStart {
    enabled: bool,
    writes: u32,
    fail_writes: bool,
}

impl InMemoryAutoStart {
    /// 指定の初期状態（規定は OFF）で作る。
    pub fn new(initially_enabled: bool) -> Self {
        Self {
            enabled: initially_enabled,
            writes: 0,
            fail_writes: false,
        }
    }

    /// 書き込みを失敗させる（エラー処理のテスト用）。
    pub fn failing_writes(mut self) -> Self {
        self.fail_writes = true;
        self
    }

    /// これまでに `set_enabled` が呼ばれた回数。
    pub fn writes(&self) -> u32 {
        self.writes
    }
}

impl AutoStartBackend for InMemoryAutoStart {
    fn is_enabled(&self) -> Result<bool, AutoStartError> {
        Ok(self.enabled)
    }

    fn set_enabled(&mut self, enabled: bool) -> Result<(), AutoStartError> {
        self.writes = self.writes.saturating_add(1);
        if self.fail_writes {
            return Err(AutoStartError::new(tr!(
                "モックの書き込みが無効化されています",
                "Writes are disabled in the mock"
            )));
        }
        self.enabled = enabled;
        Ok(())
    }
}

/// ユーザー操作によるトグル。現在値の反転を設定して新しい状態を返す。
/// 起動・終了処理から呼ばないこと（明示的な ON/OFF 操作専用）。
pub fn toggle_autostart(backend: &mut dyn AutoStartBackend) -> Result<bool, AutoStartError> {
    let current = backend.is_enabled()?;
    let next = !current;
    backend.set_enabled(next)?;
    Ok(next)
}

#[cfg(windows)]
mod windows_backend {
    use super::{format_run_command, AutoStartBackend, AutoStartError, RUN_KEY, VALUE_NAME};
    use smb_core::{tr, trf};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
    };

    fn to_wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn win32_error(action: &str, code: WIN32_ERROR) -> AutoStartError {
        AutoStartError::new(trf!(
            "{action} に失敗しました (Win32 error {})",
            "Couldn't {action} (Win32 error {})",
            code.0
        ))
    }

    /// 実レジストリ `HKCU\...\Run` を使うバックエンド。
    ///
    /// `is_enabled` は読み取りのみ。`set_enabled(true)` は値 [`VALUE_NAME`] に
    /// コマンドを書き込み、`set_enabled(false)` はその値だけを削除する。
    #[derive(Debug, Clone)]
    pub struct WindowsAutoStart {
        value_name: String,
        command: String,
    }

    impl WindowsAutoStart {
        /// 任意のコマンド文字列と値名で作る（テスト・検証用）。
        pub fn with_command(command: impl Into<String>, value_name: impl Into<String>) -> Self {
            Self {
                value_name: value_name.into(),
                command: command.into(),
            }
        }

        /// 現在の実行ファイルを起動するコマンドで作る。
        pub fn for_current_exe() -> Result<Self, AutoStartError> {
            let exe = std::env::current_exe().map_err(|err| {
                AutoStartError::new(trf!(
                    "実行ファイルパスを取得できません: {err}",
                    "Couldn't get the app's file path: {err}"
                ))
            })?;
            Ok(Self::with_command(
                format_run_command(&exe.display().to_string()),
                VALUE_NAME,
            ))
        }

        /// このバックエンドが書き込むコマンド文字列。
        pub fn command(&self) -> &str {
            &self.command
        }
    }

    impl AutoStartBackend for WindowsAutoStart {
        fn is_enabled(&self) -> Result<bool, AutoStartError> {
            let subkey = to_wide(RUN_KEY);
            let name = to_wide(&self.value_name);
            unsafe {
                let mut key = HKEY::default();
                let rc = RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(subkey.as_ptr()),
                    0,
                    KEY_QUERY_VALUE,
                    &mut key,
                );
                if rc == ERROR_FILE_NOT_FOUND {
                    return Ok(false);
                }
                if rc != ERROR_SUCCESS {
                    return Err(win32_error(
                        tr!("Run キーのオープン", "open the Run key"),
                        rc,
                    ));
                }
                let mut value_type = REG_VALUE_TYPE::default();
                let mut size: u32 = 0;
                let rc = RegQueryValueExW(
                    key,
                    PCWSTR(name.as_ptr()),
                    None,
                    Some(&mut value_type),
                    None,
                    Some(&mut size),
                );
                let _ = RegCloseKey(key);
                match rc {
                    rc if rc == ERROR_SUCCESS => Ok(true),
                    rc if rc == ERROR_FILE_NOT_FOUND => Ok(false),
                    rc => Err(win32_error(tr!("Run 値の照会", "query the Run value"), rc)),
                }
            }
        }

        fn set_enabled(&mut self, enabled: bool) -> Result<(), AutoStartError> {
            let subkey = to_wide(RUN_KEY);
            let name = to_wide(&self.value_name);
            unsafe {
                let mut key = HKEY::default();
                let rc = RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(subkey.as_ptr()),
                    0,
                    KEY_SET_VALUE,
                    &mut key,
                );
                if enabled {
                    let key_handle = if rc == ERROR_SUCCESS {
                        key
                    } else {
                        let mut created = HKEY::default();
                        let rc = RegCreateKeyExW(
                            HKEY_CURRENT_USER,
                            PCWSTR(subkey.as_ptr()),
                            0,
                            PCWSTR::null(),
                            REG_OPTION_NON_VOLATILE,
                            KEY_SET_VALUE,
                            None,
                            &mut created,
                            None,
                        );
                        if rc != ERROR_SUCCESS {
                            return Err(win32_error(
                                tr!("Run キーの作成", "create the Run key"),
                                rc,
                            ));
                        }
                        created
                    };
                    let data = to_wide(&self.command);
                    let bytes = std::slice::from_raw_parts(
                        data.as_ptr().cast::<u8>(),
                        data.len() * std::mem::size_of::<u16>(),
                    );
                    let rc =
                        RegSetValueExW(key_handle, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(bytes));
                    let _ = RegCloseKey(key_handle);
                    if rc != ERROR_SUCCESS {
                        return Err(win32_error(
                            tr!("Run 値の書き込み", "write the Run value"),
                            rc,
                        ));
                    }
                    Ok(())
                } else {
                    if rc == ERROR_FILE_NOT_FOUND {
                        // Run キー自体がない -> 削除するものもない。
                        return Ok(());
                    }
                    if rc != ERROR_SUCCESS {
                        return Err(win32_error(
                            tr!("Run キーのオープン", "open the Run key"),
                            rc,
                        ));
                    }
                    let rc = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
                    let _ = RegCloseKey(key);
                    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
                        Ok(())
                    } else {
                        Err(win32_error(tr!("Run 値の削除", "delete the Run value"), rc))
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
pub use windows_backend::WindowsAutoStart;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_in_memory_backend_is_off_and_untouched() {
        let backend = InMemoryAutoStart::default();
        assert!(!backend.is_enabled().unwrap());
        assert_eq!(backend.writes(), 0);
    }

    #[test]
    fn explicit_enable_and_disable_are_recorded() {
        let mut backend = InMemoryAutoStart::new(false);
        backend.set_enabled(true).unwrap();
        assert!(backend.is_enabled().unwrap());
        assert_eq!(backend.writes(), 1);
        backend.set_enabled(false).unwrap();
        assert!(!backend.is_enabled().unwrap());
        assert_eq!(backend.writes(), 2);
    }

    #[test]
    fn toggle_flips_state_each_time() {
        let mut backend = InMemoryAutoStart::new(false);
        assert!(toggle_autostart(&mut backend).unwrap());
        assert!(backend.is_enabled().unwrap());
        assert!(!toggle_autostart(&mut backend).unwrap());
        assert!(!backend.is_enabled().unwrap());
        assert_eq!(backend.writes(), 2);
    }

    #[test]
    fn write_errors_are_propagated_and_state_is_unchanged() {
        let mut backend = InMemoryAutoStart::new(false).failing_writes();
        let err = backend.set_enabled(true).unwrap_err();
        assert!(err.to_string().contains("自動起動の設定エラー"));
        assert!(!backend.is_enabled().unwrap());
        assert_eq!(backend.writes(), 1);
    }

    #[test]
    fn run_command_is_quoted_once() {
        assert_eq!(
            format_run_command(r"C:\Program Files\Skydive\skydive-dot-mic-bridge.exe"),
            r#""C:\Program Files\Skydive\skydive-dot-mic-bridge.exe""#
        );
        assert_eq!(
            format_run_command(r#""C:\Program Files\skydive-dot-mic-bridge.exe""#),
            r#""C:\Program Files\skydive-dot-mic-bridge.exe""#
        );
        assert_eq!(format_run_command("  C:\\app.exe  "), r#""C:\app.exe""#);
    }

    #[test]
    fn run_key_and_value_name_are_pinned() {
        assert_eq!(RUN_KEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
        assert_eq!(VALUE_NAME, "SkydiveDotMicBridge");
    }
}
