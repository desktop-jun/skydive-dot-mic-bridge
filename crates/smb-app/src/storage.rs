//! 設定ファイルの安全な保存・読み込み.
//!
//! 保存先は `%LOCALAPPDATA%\SkydiveDotMicBridge\config.json`。保存は同一ディレクトリ
//! 内の一時ファイルに書き出して `sync_all` したあと、Windows では
//! `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` で置き換える
//! （短いリトライ付き）。読み込みに失敗した場合は安全な既定値へフォールバックし、
//! 警告メッセージを返す。ここではレジストリ・デバイス・オーディオには一切触れない。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use smb_core::config::AppConfig;
use smb_core::{tr, trf};

/// アプリのデータディレクトリ名（`%LOCALAPPDATA%` 配下）。
pub const APP_DIR_NAME: &str = "SkydiveDotMicBridge";
/// 設定ファイル名。
pub const CONFIG_FILE_NAME: &str = "config.json";
/// 診断レポートの出力先ディレクトリ名。
pub const DIAGNOSTICS_DIR_NAME: &str = "diagnostics";
/// 設定ファイルとして読み込む最大サイズ（1 MiB）。これを超えるファイルは破損扱い。
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// 置き換え失敗時のリトライ回数。
const REPLACE_ATTEMPTS: u32 = 6;
/// リトライ間の待機時間（ms）。
const REPLACE_RETRY_DELAY_MS: u64 = 25;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 標準のアプリデータディレクトリ（`%LOCALAPPDATA%\SkydiveDotMicBridge`）。
pub fn default_app_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(base) if !base.is_empty() => PathBuf::from(base).join(APP_DIR_NAME),
        _ => std::env::temp_dir().join(APP_DIR_NAME),
    }
}

/// 標準の設定ファイルパス。
pub fn default_config_path() -> PathBuf {
    default_app_dir().join(CONFIG_FILE_NAME)
}

/// 標準の診断レポート出力ディレクトリ。
pub fn default_diagnostics_dir() -> PathBuf {
    default_app_dir().join(DIAGNOSTICS_DIR_NAME)
}

/// 設定読み込みの結果区分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadStatus {
    /// 既存の設定ファイルを読み込んだ。
    Loaded,
    /// ファイルが存在しない（初回起動）。安全な既定値を使用。
    Missing,
    /// 読み込み・解釈に失敗したため安全な既定値へフォールバックした。
    Recovered {
        /// フォールバック理由。
        reason: String,
    },
}

impl LoadStatus {
    /// ログに残す警告メッセージ（通常読み込みなら `None`）。
    pub fn notice(&self, path: &Path) -> Option<String> {
        match self {
            Self::Loaded => None,
            Self::Missing => Some(trf!(
                "設定ファイルがまだありません（安全な既定値で初期化: 自動起動 OFF・起動ショートカット Ctrl+Shift+Space）: {}",
                "No settings file yet (starting with safe defaults: Start with Windows off, launch shortcut Ctrl+Shift+Space): {}",
                path.display()
            )),
            Self::Recovered { reason } => Some(trf!(
                "設定ファイルを読み込めませんでした。安全な既定値にフォールバックしました（{reason}）: {}",
                "Couldn't load the settings file. Using safe defaults instead ({reason}): {}",
                path.display()
            )),
        }
    }

    /// 警告として扱うべきか。
    pub fn is_warning(&self) -> bool {
        matches!(self, Self::Recovered { .. })
    }
}

/// 設定ファイル読み込みの結果。
#[derive(Debug, Clone)]
pub struct LoadResult {
    /// 読み込んだ（またはフォールバックした）設定。
    pub config: AppConfig,
    /// 読み込み結果の区分。
    pub status: LoadStatus,
}

/// 設定ファイルを読み込む。失敗しても panic せず安全な既定値へフォールバックする。
pub fn load_config(path: &Path) -> LoadResult {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return LoadResult {
                config: AppConfig::default(),
                status: LoadStatus::Missing,
            };
        }
        Err(err) => {
            return LoadResult {
                config: AppConfig::default(),
                status: LoadStatus::Recovered {
                    reason: trf!(
                        "メタデータ取得失敗: {err}",
                        "couldn't read the file info: {err}"
                    ),
                },
            };
        }
    };
    if metadata.len() > MAX_CONFIG_BYTES {
        return LoadResult {
            config: AppConfig::default(),
            status: LoadStatus::Recovered {
                reason: trf!(
                    "ファイルサイズが上限を超えています ({} > {MAX_CONFIG_BYTES} bytes)",
                    "the file is over the size limit ({} > {MAX_CONFIG_BYTES} bytes)",
                    metadata.len()
                ),
            },
        };
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            return LoadResult {
                config: AppConfig::default(),
                status: LoadStatus::Recovered {
                    reason: trf!("読み込み失敗: {err}", "couldn't read the file: {err}"),
                },
            };
        }
    };
    if text.trim().is_empty() {
        return LoadResult {
            config: AppConfig::default(),
            status: LoadStatus::Recovered {
                reason: tr!("ファイルが空です", "the file is empty").to_string(),
            },
        };
    }
    match AppConfig::from_json_str(&text) {
        Ok(mut config) => {
            config.normalize();
            LoadResult {
                config,
                status: LoadStatus::Loaded,
            }
        }
        Err(err) => LoadResult {
            config: AppConfig::default(),
            status: LoadStatus::Recovered {
                reason: trf!("JSON 解析失敗: {err}", "couldn't parse the JSON: {err}"),
            },
        },
    }
}

/// 設定を安全に保存する（一時ファイル → sync → 原子的置き換え）。
pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), String> {
    let mut normalized = config.clone();
    normalized.normalize();
    let json = normalized.to_json_string().map_err(|err| {
        trf!(
            "設定のシリアライズに失敗: {err}",
            "Couldn't serialize the settings: {err}"
        )
    })?;
    atomic_write(path, json.as_bytes()).map_err(|err| {
        trf!(
            "設定の保存に失敗: {err}",
            "Couldn't save the settings: {err}"
        )
    })
}

/// バイト列を一時ファイル経由で原子的に書き込む。
///
/// 同じディレクトリに `<file>.tmp-<pid>-<counter>` を作って書き込み・`sync_all`
/// したあと、対象パスへ置き換える。Windows では `MoveFileExW` を使い、ウイルス
/// 対策ソフト等による一時的なロックに備えて短いリトライを行う。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp_path = temp_sibling_path(path);
    {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    let result = replace_with_retry(&tmp_path, path);
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| CONFIG_FILE_NAME.to_string());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{file_name}.tmp-{}-{nanos}-{counter}", std::process::id());
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

fn replace_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_error = None;
    for _ in 0..REPLACE_ATTEMPTS {
        match replace_file_once(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_error = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(REPLACE_RETRY_DELAY_MS));
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        std::io::Error::other(tr!("置き換えに失敗しました", "Couldn't replace the file"))
    }))
}

#[cfg(windows)]
fn replace_file_once(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let from_wide: Vec<u16> = from
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let to_wide: Vec<u16> = to
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        MoveFileExW(
            PCWSTR(from_wide.as_ptr()),
            PCWSTR(to_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|err| std::io::Error::other(err.message().to_string()))
}

#[cfg(not(windows))]
fn replace_file_once(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smb_core::config::TxProfile;
    use smb_core::identity::TxId;
    use smb_core::mode::TxMode;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "smb-app-test-{tag}-{}-{nanos}-{counter}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn file(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn missing_file_gives_safe_defaults() {
        let dir = TempDir::new("missing");
        let path = dir.file("config.json");
        let result = load_config(&path);
        assert_eq!(result.status, LoadStatus::Missing);
        let config = result.config;
        assert!(!config.master_enabled);
        assert!(!config.auto_start);
        assert_eq!(
            config.skydive_launch_shortcut.as_deref(),
            Some("Ctrl+Shift+Space")
        );
        assert_eq!(config.effective_double_tap_window_ms(), 350);
        // 読み込みだけでファイルを作らない。
        assert!(!path.exists());
        let notice = result.status.notice(&path).unwrap();
        assert!(notice.contains("既定値"));
        assert!(notice.contains("自動起動 OFF"));
        assert!(!LoadStatus::Missing.is_warning());
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = TempDir::new("roundtrip");
        let path = dir.file("config.json");
        let mut config = AppConfig::default();
        let tx_id = TxId::HardwareSerial("1234567890ABCD".to_string());
        config.tx_profiles.insert(
            tx_id.storage_key(),
            TxProfile {
                display_name: Some("マイクA".to_string()),
                mode: TxMode::Skydive,
            },
        );
        config.skydive_launch_shortcut = Some("Ctrl+Space".to_string());
        config.auto_start = true;
        save_config(&path, &config).expect("save");
        assert!(path.exists());

        let loaded = load_config(&path);
        assert_eq!(loaded.status, LoadStatus::Loaded);
        assert_eq!(loaded.config.tx_mode(&tx_id), TxMode::Skydive);
        assert_eq!(
            loaded
                .config
                .tx_profile(&tx_id)
                .and_then(|profile| profile.display_name.as_deref()),
            Some("マイクA")
        );
        assert_eq!(
            loaded.config.skydive_launch_shortcut.as_deref(),
            Some("Ctrl+Space")
        );
        assert!(loaded.config.auto_start);
        assert!(loaded.status.notice(&path).is_none());
    }

    #[test]
    fn corrupt_json_falls_back_to_defaults_with_warning() {
        let dir = TempDir::new("corrupt");
        let path = dir.file("config.json");
        fs::write(&path, b"{ this is not valid json").unwrap();
        let result = load_config(&path);
        assert!(matches!(result.status, LoadStatus::Recovered { .. }));
        assert!(!result.config.master_enabled);
        assert!(!result.config.auto_start);
        assert_eq!(
            result.config.skydive_launch_shortcut.as_deref(),
            Some("Ctrl+Shift+Space")
        );
        let notice = result.status.notice(&path).unwrap();
        assert!(notice.contains("安全な既定値にフォールバック"));
        assert!(result.status.is_warning());
        // 破損ファイルは勝手に上書きしない。
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("not valid json"));
    }

    #[test]
    fn empty_file_falls_back_with_warning() {
        let dir = TempDir::new("empty");
        let path = dir.file("config.json");
        fs::write(&path, b"   \n").unwrap();
        let result = load_config(&path);
        assert!(matches!(result.status, LoadStatus::Recovered { .. }));
        assert!(!result.config.auto_start);
    }

    #[test]
    fn invalid_utf8_falls_back_with_warning() {
        let dir = TempDir::new("invalid-utf8");
        let path = dir.file("config.json");
        fs::write(&path, [0xFF, 0xFE, 0x00, 0x81]).unwrap();
        let result = load_config(&path);
        assert!(matches!(result.status, LoadStatus::Recovered { .. }));
        assert!(!result.config.master_enabled);
    }

    #[test]
    fn oversized_file_falls_back_with_warning() {
        let dir = TempDir::new("oversized");
        let path = dir.file("config.json");
        fs::write(&path, vec![b' '; (MAX_CONFIG_BYTES as usize) + 8]).unwrap();
        let result = load_config(&path);
        match result.status {
            LoadStatus::Recovered { reason } => assert!(reason.contains("上限")),
            other => panic!("unexpected status: {other:?}"),
        }
    }

    #[test]
    fn save_creates_missing_parent_directories() {
        let dir = TempDir::new("mkdir");
        let path = dir.file("nested").join("deeper").join("config.json");
        save_config(&path, &AppConfig::default()).expect("save into new dirs");
        assert!(path.exists());
        let loaded = load_config(&path);
        assert_eq!(loaded.status, LoadStatus::Loaded);
    }

    #[test]
    fn atomic_write_replaces_existing_file_and_leaves_no_temp_files() {
        let dir = TempDir::new("atomic");
        let path = dir.file("config.json");
        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        let leftovers: Vec<String> = fs::read_dir(&dir.path)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    }

    #[test]
    fn temp_sibling_paths_are_unique() {
        let path = PathBuf::from("C:\\data\\config.json");
        let a = temp_sibling_path(&path);
        let b = temp_sibling_path(&path);
        assert_ne!(a, b);
        assert_eq!(a.parent(), path.parent());
        assert!(a
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("config.json.tmp-"));
    }

    #[test]
    fn default_paths_use_app_directory_name() {
        let config_path = default_config_path();
        assert_eq!(config_path.file_name().unwrap(), "config.json");
        assert_eq!(
            config_path.parent().unwrap().file_name().unwrap(),
            APP_DIR_NAME
        );
        let diag_dir = default_diagnostics_dir();
        assert_eq!(diag_dir.file_name().unwrap(), DIAGNOSTICS_DIR_NAME);
        assert_eq!(diag_dir.parent(), config_path.parent());
    }
}
