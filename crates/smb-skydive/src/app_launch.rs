//! Opening the Skydive app when no `Skydive.exe` process exists at all.
//!
//! Skydive's own launch shortcut only works while `Skydive.exe` is waiting in
//! the background. With no process at all nothing receives the keys, so the
//! only way to bring Skydive up is the way the Start menu does it: activating
//! the packaged app entry `OpenAI.Codex_2p2nqsd0c76g0!Skydive`
//! ([`SKYDIVE_APP_USER_MODEL_ID`]). Windows then starts the app's own
//! launcher with the arguments from the package manifest.
//!
//! `Skydive.exe` itself is never started from here: it needs a connection
//! that only its own launcher sets up.
//!
//! [`SkydiveAppLauncher`] is the seam the controller uses, so tests replace
//! it with a mock and nothing is ever opened by a test.
//! [`WindowsSkydiveAppLauncher`] is the real one. It
//!
//! * looks at the process list itself right before it opens anything, and
//!   refuses when `Skydive.exe` exists or the list cannot be read (the app is
//!   opened only when it is known not to be running);
//! * asks the Windows shell to activate the app entry with
//!   `AO_NOERRORUI`, so a missing app is an error value and never a dialog;
//! * changes nothing: no registry, no settings, no files.

use std::fmt;

/// The packaged Skydive app entry (application user model ID), as the Start
/// menu shortcut of Skydive names it.
pub const SKYDIVE_APP_USER_MODEL_ID: &str = "OpenAI.Codex_2p2nqsd0c76g0!Skydive";

/// Why the Skydive app was not opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppLaunchError {
    /// A `Skydive.exe` process exists after all: nothing is opened (its own
    /// launch shortcut is the way to bring it up).
    AlreadyRunning,
    /// The process list could not be read, so it is not known that Skydive
    /// is absent: nothing is opened.
    ProcessCheckFailed(String),
    /// Windows refused to activate the app entry (for example because the
    /// app is not installed). No dialog is shown.
    Activation {
        /// The `HRESULT` Windows returned.
        hresult: i32,
        /// The system message for it.
        detail: String,
    },
    /// Opening the app is not available on this platform or in this build.
    Unsupported,
}

impl fmt::Display for AppLaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => write!(
                f,
                "a {} process exists after all, so the app was not opened",
                crate::uia::SKYDIVE_PROCESS_NAME
            ),
            Self::ProcessCheckFailed(detail) => write!(
                f,
                "the process list could not be read ({detail}), so the app was not opened"
            ),
            Self::Activation { hresult, detail } => write!(
                f,
                "Windows did not activate the app (0x{:08X}: {detail})",
                *hresult as u32
            ),
            Self::Unsupported => write!(f, "opening the app is not supported here"),
        }
    }
}

impl std::error::Error for AppLaunchError {}

/// Opens the Skydive app when no `Skydive.exe` process exists.
///
/// The controller calls this at most once per press, only in
/// [`crate::controller::ExecutionMode::Live`], and only when the state it
/// just read is "not running, and no process".
pub trait SkydiveAppLauncher {
    /// The app entry this launcher opens, for the log.
    fn app_id(&self) -> &str;

    /// Open the app once. Returning `Ok` means Windows accepted the request;
    /// whether Skydive came up is for the caller to observe.
    fn launch(&mut self) -> Result<(), AppLaunchError>;
}

/// Windows implementation of [`SkydiveAppLauncher`]: the shell's application
/// activation manager, without any error dialog.
#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct WindowsSkydiveAppLauncher {
    app_id: String,
}

#[cfg(windows)]
impl Default for WindowsSkydiveAppLauncher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl WindowsSkydiveAppLauncher {
    /// A launcher for the packaged Skydive app
    /// ([`SKYDIVE_APP_USER_MODEL_ID`]).
    pub fn new() -> Self {
        Self {
            app_id: SKYDIVE_APP_USER_MODEL_ID.to_string(),
        }
    }
}

#[cfg(windows)]
impl SkydiveAppLauncher for WindowsSkydiveAppLauncher {
    fn app_id(&self) -> &str {
        &self.app_id
    }

    fn launch(&mut self) -> Result<(), AppLaunchError> {
        // The caller saw no process a moment ago. Look again here, with a
        // read that can fail: the app is opened only when Skydive is known
        // to be absent, never on a guess.
        match windows_impl::skydive_process_exists() {
            Ok(false) => {}
            Ok(true) => return Err(AppLaunchError::AlreadyRunning),
            Err(detail) => return Err(AppLaunchError::ProcessCheckFailed(detail)),
        }
        windows_impl::activate(&self.app_id).map(|_| ())
    }
}

#[cfg(windows)]
mod windows_impl {
    use windows::core::{Error, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::Shell::{
        ApplicationActivationManager, IApplicationActivationManager, AO_NOERRORUI,
    };

    use super::AppLaunchError;
    use crate::uia::SKYDIVE_PROCESS_NAME;

    fn failure(error: &Error) -> AppLaunchError {
        AppLaunchError::Activation {
            hresult: error.code().0,
            detail: error.message().to_string(),
        }
    }

    /// Whether a `Skydive.exe` process exists. Unlike the process list the
    /// state is read from, a failure here is an error and not "none".
    pub(super) fn skydive_process_exists() -> Result<bool, String> {
        // SAFETY: a read-only snapshot of the process list. `entry` is a
        // plain structure with its size set as the API requires, and the
        // snapshot handle is closed on every path.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
                .map_err(|error| format!("CreateToolhelp32Snapshot: {error}"))?;
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut result = Ok(false);
            match Process32FirstW(snapshot, &mut entry) {
                Ok(()) => loop {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|&unit| unit == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                    if name.eq_ignore_ascii_case(SKYDIVE_PROCESS_NAME) {
                        result = Ok(true);
                        break;
                    }
                    if let Err(error) = Process32NextW(snapshot, &mut entry) {
                        if error.code() != ERROR_NO_MORE_FILES.to_hresult() {
                            result = Err(format!("Process32NextW: {error}"));
                        }
                        break;
                    }
                },
                Err(error) => result = Err(format!("Process32FirstW: {error}")),
            }
            let _ = CloseHandle(snapshot);
            result
        }
    }

    /// Ask the shell to activate `app_id`, with no arguments of our own and
    /// without any error dialog. Returns the process ID Windows reports.
    pub(super) fn activate(app_id: &str) -> Result<u32, AppLaunchError> {
        let app_id = HSTRING::from(app_id);
        // SAFETY: plain COM calls on this thread. The worker thread this
        // runs on already has COM (multithreaded, for UI Automation): the
        // call below then only adds a reference, which is given back. A
        // thread with the other kind of apartment answers
        // `RPC_E_CHANGED_MODE`: COM is there, is used as it is and is not
        // given back. The interface pointer is released before any of that,
        // when `manager` goes out of scope.
        unsafe {
            let init = CoInitializeEx(None, COINIT_MULTITHREADED);
            if init.is_err() && init != RPC_E_CHANGED_MODE {
                return Err(failure(&Error::from(init)));
            }
            let result = (|| {
                let manager: IApplicationActivationManager =
                    CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
                manager.ActivateApplication(&app_id, PCWSTR::null(), AO_NOERRORUI)
            })();
            if init.is_ok() {
                CoUninitialize();
            }
            result.map_err(|error| failure(&error))
        }
    }

    #[cfg(test)]
    mod tests {
        use windows::Win32::System::Com::{COINIT, COINIT_APARTMENTTHREADED};

        use super::*;

        const NO_SUCH_APP: &str = "SmbTest.NoSuchPackage_0000000000000!NoSuchApp";

        /// Activate an app entry that exists nowhere, on a thread whose COM
        /// is already set up the given way (or not at all), and say whether
        /// COM is still set up that way afterwards.
        fn activate_nothing_on_a_thread_with(apartment: Option<COINIT>) -> AppLaunchError {
            std::thread::spawn(move || {
                // SAFETY: COM calls on this thread only, balanced below.
                unsafe {
                    if let Some(apartment) = apartment {
                        assert!(CoInitializeEx(None, apartment).is_ok());
                    }
                    let error = activate(NO_SUCH_APP).expect_err("nothing to activate");
                    if let Some(apartment) = apartment {
                        // Still initialised, the same way: asking again for
                        // the same apartment is "already done" (S_FALSE),
                        // not a first initialisation (S_OK).
                        let again = CoInitializeEx(None, apartment);
                        assert_eq!(again.0, 1, "COM was torn down or changed");
                        CoUninitialize();
                        CoUninitialize();
                    }
                    error
                }
            })
            .join()
            .expect("the thread finished")
        }

        #[test]
        fn the_callers_com_apartment_is_left_exactly_as_it_was() {
            // The worker thread (multithreaded, like UI Automation there), a
            // thread with the other kind of apartment, and a thread without
            // COM: each time a silent error, and COM as it was before.
            for apartment in [
                Some(COINIT_MULTITHREADED),
                Some(COINIT_APARTMENTTHREADED),
                None,
            ] {
                let error = activate_nothing_on_a_thread_with(apartment);
                assert!(
                    matches!(error, AppLaunchError::Activation { hresult, .. } if hresult < 0),
                    "{apartment:?}: {error:?}"
                );
            }
        }

        #[test]
        fn the_process_list_can_be_read() {
            // Whatever the answer is on this machine, it is an answer.
            assert!(skydive_process_exists().is_ok());
        }

        #[test]
        fn an_app_that_is_not_installed_is_an_error_and_never_a_dialog() {
            // An app entry that exists nowhere: nothing can be opened by
            // this. The real entry is never activated by a test.
            let error = activate(NO_SUCH_APP).expect_err("nothing to activate");
            assert!(
                matches!(error, AppLaunchError::Activation { hresult, .. } if hresult < 0),
                "{error:?}"
            );
            assert!(error.to_string().contains("Windows did not activate"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_entry_is_the_packaged_skydive_app() {
        // Family name of the package, then the entry in its manifest.
        assert_eq!(
            SKYDIVE_APP_USER_MODEL_ID,
            "OpenAI.Codex_2p2nqsd0c76g0!Skydive"
        );
        #[cfg(windows)]
        assert_eq!(
            WindowsSkydiveAppLauncher::new().app_id(),
            SKYDIVE_APP_USER_MODEL_ID
        );
    }

    #[test]
    fn every_refusal_says_that_nothing_was_opened_or_why_windows_refused() {
        assert!(AppLaunchError::AlreadyRunning
            .to_string()
            .contains("was not opened"));
        assert!(AppLaunchError::ProcessCheckFailed("x".into())
            .to_string()
            .contains("was not opened"));
        let refused = AppLaunchError::Activation {
            hresult: 0x8027_0254_u32 as i32,
            detail: "not installed".into(),
        };
        assert_eq!(
            refused.to_string(),
            "Windows did not activate the app (0x80270254: not installed)"
        );
        assert!(AppLaunchError::Unsupported
            .to_string()
            .contains("not supported"));
    }
}
