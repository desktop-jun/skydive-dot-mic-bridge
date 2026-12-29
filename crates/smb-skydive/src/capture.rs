//! Read-only view of whether `Skydive.exe` has the microphone open.
//!
//! Windows keeps one audio session per process on every capture endpoint.
//! Enumerating those sessions is not subject to UIPI: a medium-integrity
//! process can read the session state of the high-integrity `Skydive.exe`
//! (recorded on a real machine: `Inactive` while idle, `Active` while
//! listening, from both a medium and an elevated reader).
//!
//! Nothing here changes an audio setting, a volume, a mute flag or a default
//! device. The only calls are enumerations and `Get*` reads.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Whether `Skydive.exe` currently has a running capture stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CaptureState {
    /// Not read, or the read failed for at least one endpoint and no endpoint
    /// showed an active session. Never treated as "not capturing".
    #[default]
    Unknown,
    /// Every capture endpoint was read and none has a session of the process.
    NoSession,
    /// The process has a capture session, and none is running.
    Inactive,
    /// At least one capture session of the process is running.
    Active,
}

impl CaptureState {
    /// `Some(true)` while capturing, `Some(false)` when confirmed not
    /// capturing, `None` when it could not be read.
    pub const fn active(self) -> Option<bool> {
        match self {
            Self::Active => Some(true),
            Self::Inactive | Self::NoSession => Some(false),
            Self::Unknown => None,
        }
    }

    /// True only for [`CaptureState::Active`].
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

impl fmt::Display for CaptureState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "unknown",
            Self::NoSession => "no-session",
            Self::Inactive => "inactive",
            Self::Active => "active",
        })
    }
}

/// What one capture endpoint showed for the target process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointCapture {
    /// The endpoint or one of its sessions could not be read.
    Failed,
    /// The endpoint was read and the process has no live session on it.
    NoSession,
    /// The process has a session on the endpoint and it is not running.
    Inactive,
    /// The process has a running session on the endpoint.
    Active,
}

/// Combine the per-endpoint results into one [`CaptureState`].
///
/// * any `Active` endpoint wins: the microphone is in use;
/// * otherwise any `Failed` endpoint makes the whole answer `Unknown`
///   (an unread endpoint could be the active one);
/// * otherwise `Inactive` if a session exists anywhere, else `NoSession`.
///
/// `enumeration_failed` covers a failure before any endpoint was read.
pub fn aggregate_capture(endpoints: &[EndpointCapture], enumeration_failed: bool) -> CaptureState {
    if endpoints.contains(&EndpointCapture::Active) {
        return CaptureState::Active;
    }
    if enumeration_failed || endpoints.contains(&EndpointCapture::Failed) {
        return CaptureState::Unknown;
    }
    if endpoints.contains(&EndpointCapture::Inactive) {
        CaptureState::Inactive
    } else {
        CaptureState::NoSession
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::cell::{Cell, RefCell};

    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        eCapture, AudioSessionStateActive, AudioSessionStateInactive, IAudioSessionControl2,
        IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

    use super::{aggregate_capture, CaptureState, EndpointCapture};

    unsafe fn read_endpoint(device: &IMMDevice, process_ids: &[u32]) -> EndpointCapture {
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return EndpointCapture::Failed;
        };
        let Ok(sessions) = manager.GetSessionEnumerator() else {
            return EndpointCapture::Failed;
        };
        let Ok(count) = sessions.GetCount() else {
            return EndpointCapture::Failed;
        };
        let mut result = EndpointCapture::NoSession;
        for index in 0..count {
            let Ok(control) = sessions.GetSession(index) else {
                return EndpointCapture::Failed;
            };
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                return EndpointCapture::Failed;
            };
            // The system-sounds session reports process id 0 with a non-zero
            // HRESULT; any failure here simply means "not our process".
            let Ok(process_id) = control2.GetProcessId() else {
                continue;
            };
            if !process_ids.contains(&process_id) {
                continue;
            }
            let Ok(state) = control.GetState() else {
                return EndpointCapture::Failed;
            };
            if state == AudioSessionStateActive {
                return EndpointCapture::Active;
            }
            if state == AudioSessionStateInactive {
                result = EndpointCapture::Inactive;
            }
            // An expired session is a closed one: it counts as no session.
        }
        result
    }

    /// Read the capture state with the given device enumerator. `None` when
    /// the enumerator itself failed (the caller should not keep it).
    unsafe fn read_with(
        enumerator: &IMMDeviceEnumerator,
        process_ids: &[u32],
    ) -> Option<CaptureState> {
        let devices = enumerator
            .EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
            .ok()?;
        let count = devices.GetCount().ok()?;
        let mut endpoints = Vec::with_capacity(count as usize);
        for index in 0..count {
            match devices.Item(index) {
                Ok(device) => endpoints.push(read_endpoint(&device, process_ids)),
                Err(_) => endpoints.push(EndpointCapture::Failed),
            }
        }
        Some(aggregate_capture(&endpoints, false))
    }

    unsafe fn create_enumerator() -> Option<IMMDeviceEnumerator> {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()
    }

    /// Read the capture state of the given processes on every active capture
    /// endpoint. COM must already be initialized on the calling thread.
    ///
    /// Read-only: enumerations and `Get*` calls only.
    pub fn read_capture_state(process_ids: &[u32]) -> CaptureState {
        CaptureReader::new().read(process_ids)
    }

    /// [`read_capture_state`] for a periodic reader: the device enumerator is
    /// created once and used again on every read. It is created again only
    /// after a read through it failed.
    ///
    /// COM must be initialized on the thread that uses the reader, and the
    /// reader must be released ([`CaptureReader::release`] or drop) before COM
    /// is uninitialized on that thread.
    #[derive(Default)]
    pub struct CaptureReader {
        enumerator: RefCell<Option<IMMDeviceEnumerator>>,
        created: Cell<u32>,
    }

    impl CaptureReader {
        /// A reader without an enumerator yet (created on the first read).
        pub fn new() -> Self {
            Self::default()
        }

        /// Capture state of the given processes. Read-only.
        pub fn read(&self, process_ids: &[u32]) -> CaptureState {
            if process_ids.is_empty() {
                return CaptureState::NoSession;
            }
            let mut slot = self.enumerator.borrow_mut();
            if slot.is_none() {
                // SAFETY: COM is initialized on this thread (type contract).
                *slot = unsafe { create_enumerator() };
                if slot.is_some() {
                    self.created.set(self.created.get().saturating_add(1));
                }
            }
            let Some(enumerator) = slot.as_ref() else {
                return aggregate_capture(&[], true);
            };
            // SAFETY: read-only enumerations on a live enumerator.
            match unsafe { read_with(enumerator, process_ids) } {
                Some(state) => state,
                None => {
                    // The enumerator may be stale (audio service restart):
                    // forget it so the next read creates a new one.
                    *slot = None;
                    aggregate_capture(&[], true)
                }
            }
        }

        /// How many device enumerators this reader has created so far.
        pub fn enumerators_created(&self) -> u32 {
            self.created.get()
        }

        /// Release the cached COM object.
        pub fn release(&self) {
            *self.enumerator.borrow_mut() = None;
        }
    }
}

#[cfg(windows)]
pub use windows_impl::{read_capture_state, CaptureReader};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_active_endpoint_wins_even_when_another_endpoint_failed() {
        let endpoints = [
            EndpointCapture::Failed,
            EndpointCapture::Inactive,
            EndpointCapture::Active,
        ];
        assert_eq!(aggregate_capture(&endpoints, false), CaptureState::Active);
    }

    #[test]
    fn a_failed_endpoint_is_never_reported_as_not_capturing() {
        let endpoints = [EndpointCapture::Inactive, EndpointCapture::Failed];
        assert_eq!(aggregate_capture(&endpoints, false), CaptureState::Unknown);
        assert_eq!(
            aggregate_capture(&[EndpointCapture::NoSession], true),
            CaptureState::Unknown
        );
        assert_eq!(aggregate_capture(&[], true), CaptureState::Unknown);
    }

    #[test]
    fn inactive_and_no_session_are_distinguished() {
        let with_session = [EndpointCapture::NoSession, EndpointCapture::Inactive];
        assert_eq!(
            aggregate_capture(&with_session, false),
            CaptureState::Inactive
        );
        assert_eq!(
            aggregate_capture(&[EndpointCapture::NoSession], false),
            CaptureState::NoSession
        );
        // A machine without any capture endpoint has nothing capturing.
        assert_eq!(aggregate_capture(&[], false), CaptureState::NoSession);
    }

    #[cfg(windows)]
    #[test]
    fn the_reader_keeps_one_enumerator_across_reads() {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

        std::thread::spawn(|| {
            // SAFETY: COM is initialized and uninitialized on this thread only.
            let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let reader = CaptureReader::new();
            // No process: answered without touching the audio system.
            assert_eq!(reader.read(&[]), CaptureState::NoSession);
            assert_eq!(reader.enumerators_created(), 0);

            let own = [std::process::id()];
            let first = reader.read(&own);
            let created = reader.enumerators_created();
            for _ in 0..5 {
                assert_eq!(reader.read(&own), first);
            }
            if first != CaptureState::Unknown {
                // Six successful reads used the one enumerator.
                assert_eq!(created, 1);
                assert_eq!(reader.enumerators_created(), 1);
                // This test process never opens a capture stream.
                assert_ne!(first, CaptureState::Active);
            }
            reader.release();
            if initialized {
                // SAFETY: balanced with the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
        })
        .join()
        .expect("capture reader thread");
    }

    #[test]
    fn only_confirmed_states_answer_the_active_question() {
        assert_eq!(CaptureState::Active.active(), Some(true));
        assert_eq!(CaptureState::Inactive.active(), Some(false));
        assert_eq!(CaptureState::NoSession.active(), Some(false));
        assert_eq!(CaptureState::Unknown.active(), None);
        assert_eq!(CaptureState::default(), CaptureState::Unknown);
    }
}
