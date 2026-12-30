//! Live (real-hardware) receiver adapter for the tray application.
//!
//! # Safety contract
//!
//! * **Zero-driver HID**: the DJI receiver's Consumer Control collection
//!   (Usage Page `0x000C`, Usage `0x0001`) is opened read-only
//!   (`GENERIC_READ` with `FILE_SHARE_READ | FILE_SHARE_WRITE`). No output or
//!   feature report is ever written to it.
//! * **Optional passive Bulk**: used only when [`probe_bulk_access`] reports the
//!   interface is already bound to WinUSB. The driver is never installed,
//!   replaced or touched. The only frame that may ever be written is the
//!   allow-listed read-only `Get version` request
//!   ([`AllowlistedCommandFrame`]).
//! * **Device isolation**: only HID collections whose device interface path
//!   carries the DJI vendor ID and whose HID attributes match that vendor
//!   are considered. The input descriptor must advertise Volume Increment.
//! * **Fail-closed hand-off**: Consumer Control reports carry no transmitter slot. The
//!   [`RawButtonEvent`] produced here has `tx_slot: None`; the bridge engine
//!   only accepts it when a single verified transmitter is present (or an
//!   explicit receiver-level manual binding exists) and otherwise denies it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver as CommandReceiver, Sender as CommandSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidP_GetCaps, HidP_GetSpecificButtonCaps, HidP_GetUsages, HidP_Input, HidP_MaxUsageListLength,
    HIDD_ATTRIBUTES, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, HANDLE, HWND, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, ResetEvent, SetEvent, SetThreadPriority,
    WaitForMultipleObjects, INFINITE, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use smb_core::event::{ButtonKind, EventEvidence, RawButtonAction, RawButtonEvent};
use smb_core::safety::AllowlistedCommandFrame;
use smb_core::volume_suppression::{monotonic_now_ms, VolumeSuppressionGate};
use smb_core::{parse_device_id, trf, DJI_VENDOR_ID};

use crate::adapter::{AdapterError, AdapterEvent, EventWaker, ReceiverAdapter};
use crate::bulk::{probe_bulk_access, BulkAccessStatus, BulkMonitor, WinUsbBulkReader};
use crate::duml::build_get_version_v2;

/// Known receiver product IDs. Other DJI products can also expose Consumer Control.
pub const SUPPORTED_RECEIVER_PIDS: [u16; 3] = [0x4015, 0x4115, 0x4011];

/// Usage page of the COL01 consumer control collection.
pub const COL01_USAGE_PAGE: u16 = 0x000C;
/// Usage of the COL01 consumer control collection.
pub const COL01_USAGE: u16 = 0x0001;
/// Consumer Control Volume Increment button usage.
pub const VOLUME_INCREMENT_USAGE: u16 = 0x00E9;
/// HID report id carrying the lower link button (Consumer: Volume Increment).
pub const COL01_REPORT_ID: u8 = 0x06;
/// Payload byte for a pressed Volume Increment button.
pub const COL01_VOLUME_INCREMENT_PRESSED: u8 = 0x01;

/// Fallback interval of the HID lookup. Plugging and unplugging is reported
/// by the application (`WM_DEVICECHANGE` → [`ReceiverAdapter::refresh_devices`])
/// and by a reader whose device went away; this slow lookup only covers a
/// notification that never arrived.
const HID_ENUMERATE_INTERVAL: Duration = Duration::from_secs(5);
/// Pause before a Bulk session that ended with an error is tried again.
const BULK_REPROBE_DELAY: Duration = Duration::from_millis(1500);
/// How often a Bulk session that ended with an error is tried again before
/// the worker goes back to waiting for a device change.
const BULK_SESSION_RETRIES: u32 = 3;
/// Pause before the PnP lookup is tried again after it failed itself.
const BULK_ENUMERATION_RETRY_DELAY: Duration = Duration::from_secs(30);
const BULK_READ_BUFFER_LEN: usize = 4096;

/// Returns `true` when the HID device interface path identifies a DJI
/// receiver (`vid_2ca3` token) and not some other HID device.
pub fn is_dji_hid_path(device_path: &str) -> bool {
    let Some((_, hardware_id)) = device_path.split_once('#') else {
        return false;
    };
    let Some((hardware_id, _)) = hardware_id.split_once('#') else {
        return false;
    };
    parse_device_id(hardware_id).is_some_and(|id| id.is_dji())
}

/// Decode one COL01 input report and update the latched pressed state.
///
/// Returns `true` only on the rising edge (`06 01` after a released state).
/// `06 00` clears the latch; repeated `06 01` while held does not re-fire.
/// Any other report is ignored and leaves the latch untouched.
pub fn decode_col01_report(report: &[u8], pressed: &mut bool) -> bool {
    if report.len() < 2 || report[0] != COL01_REPORT_ID {
        return false;
    }
    match report[1] {
        COL01_VOLUME_INCREMENT_PRESSED => {
            if *pressed {
                false
            } else {
                *pressed = true;
                true
            }
        }
        0x00 => {
            *pressed = false;
            false
        }
        _ => false,
    }
}

/// Rewrite the receiver instance id of an [`AdapterEvent`] produced by the
/// passive Bulk decoder (`"bulk-passive"`) to the connected receiver's HID
/// instance path so both event sources speak about the same receiver.
fn retarget_event(event: AdapterEvent, rx_instance_id: &str) -> AdapterEvent {
    match event {
        AdapterEvent::ReceiverConnected { rx_serial, .. } => AdapterEvent::ReceiverConnected {
            rx_instance_id: rx_instance_id.to_string(),
            rx_serial,
        },
        AdapterEvent::ReceiverDisconnected { .. } => AdapterEvent::ReceiverDisconnected {
            rx_instance_id: rx_instance_id.to_string(),
        },
        AdapterEvent::TransmitterSnapshot {
            rx_serial,
            mut observations,
            ..
        } => {
            for observation in &mut observations {
                observation.rx_instance_id = rx_instance_id.to_string();
            }
            AdapterEvent::TransmitterSnapshot {
                rx_instance_id: rx_instance_id.to_string(),
                rx_serial,
                observations,
            }
        }
        AdapterEvent::Button(mut raw) => {
            raw.rx_instance_id = rx_instance_id.to_string();
            AdapterEvent::Button(raw)
        }
        AdapterEvent::TransmitterTelemetry { telemetry, .. } => {
            AdapterEvent::TransmitterTelemetry {
                rx_instance_id: rx_instance_id.to_string(),
                telemetry,
            }
        }
        AdapterEvent::AudioRouting { status, .. } => AdapterEvent::AudioRouting {
            rx_instance_id: rx_instance_id.to_string(),
            status,
        },
        AdapterEvent::ReceiverInfo(mut info) => {
            info.rx_instance_id = rx_instance_id.to_string();
            AdapterEvent::ReceiverInfo(info)
        }
        AdapterEvent::ProtocolUnknown { detail, .. } => AdapterEvent::ProtocolUnknown {
            rx_instance_id: Some(rx_instance_id.to_string()),
            detail,
        },
        AdapterEvent::UnrelatedUsbDevice { description } => {
            AdapterEvent::UnrelatedUsbDevice { description }
        }
    }
}

/// Reason string for a `TransmitterSnapshot` returned by `retarget_event` in
/// tests (keeps the helper above exercised without opening real hardware).
#[cfg(test)]
fn sample_observation(rx_instance_id: &str) -> smb_core::identity::TxObservation {
    smb_core::identity::TxObservation {
        rx_instance_id: rx_instance_id.to_string(),
        rx_serial: Some("0123456789ABCD".to_string()),
        slot: smb_core::identity::TxSlot::Tx1,
        tx_serial: Some("ABCDEF01234567".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Win32 HID enumeration and overlapped reading
// ---------------------------------------------------------------------------

struct LiveState {
    events: VecDeque<AdapterEvent>,
    /// Every DJI receiver whose COL01 collection is currently open.
    active: BTreeSet<String>,
    /// Bumped by every full resynchronisation so readers drop stale state.
    generation: u64,
    started: Instant,
    waker: Option<EventWaker>,
}

impl LiveState {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
            active: BTreeSet::new(),
            generation: 0,
            started: Instant::now(),
            waker: None,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn connect(&mut self, rx_instance_id: String) {
        self.active.insert(rx_instance_id.clone());
        self.events.push_back(AdapterEvent::ReceiverConnected {
            rx_instance_id,
            rx_serial: None,
        });
    }

    fn disconnect(&mut self, rx_instance_id: &str) {
        self.active.remove(rx_instance_id);
        self.events.push_back(AdapterEvent::ReceiverDisconnected {
            rx_instance_id: rx_instance_id.to_string(),
        });
    }

    /// Re-announce every open receiver. Button presses queued before the
    /// resynchronisation are stale and dropped.
    fn reannounce(&mut self) {
        self.generation += 1;
        self.events
            .retain(|event| !matches!(event, AdapterEvent::Button(_)));
        for rx_instance_id in self.active.clone() {
            self.disconnect(&rx_instance_id);
            self.connect(rx_instance_id);
        }
    }

    fn push_button(&mut self, event: RawButtonEvent) {
        if self.active.contains(&event.rx_instance_id) {
            self.events.push_back(AdapterEvent::Button(event));
        }
    }

    fn push_bulk_events(&mut self, rx_instance_id: &str, events: Vec<AdapterEvent>) {
        if self.sole_rx().as_deref() != Some(rx_instance_id) {
            return;
        }
        for event in events {
            self.events.push_back(retarget_event(event, rx_instance_id));
        }
    }

    /// The connected receiver, only when there is exactly one. Bulk telemetry
    /// carries no receiver identity, so it is not attributed otherwise.
    fn sole_rx(&self) -> Option<String> {
        if self.active.len() == 1 {
            self.active.iter().next().cloned()
        } else {
            None
        }
    }

    fn take_events(&mut self) -> Vec<AdapterEvent> {
        self.events.drain(..).collect()
    }
}

/// What the worker threads sleep on instead of polling.
///
/// Every device change bumps the generation and wakes the sleepers: a
/// refresh requested by the application, a receiver that was opened, a reader
/// that ended, and the shutdown of the adapter. A worker remembers the
/// generation it last acted on, so a change that happens while it is busy is
/// not lost: its next wait returns at once.
#[derive(Default)]
struct WakeSignal {
    generation: Mutex<u64>,
    changed: Condvar,
}

impl WakeSignal {
    fn generation(&self) -> u64 {
        *self
            .generation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn notify(&self) {
        let mut generation = self
            .generation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }

    /// Sleep until the generation differs from `seen`, or until `timeout`
    /// has passed (`None`: no time limit). Returns `true` when the
    /// generation changed. The thread does not wake up in between.
    fn wait(&self, seen: u64, timeout: Option<Duration>) -> bool {
        let guard = self
            .generation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let guard = match timeout {
            Some(timeout) => {
                self.changed
                    .wait_timeout_while(guard, timeout, |generation| *generation == seen)
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0
            }
            None => self
                .changed
                .wait_while(guard, |generation| *generation == seen)
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        };
        *guard != seen
    }
}

/// Invoke the registered waker without holding the state lock.
fn wake(state: &Mutex<LiveState>) {
    let waker = state.lock().ok().and_then(|guard| guard.waker.clone());
    if let Some(waker) = waker {
        waker();
    }
}

enum ReadOutcome {
    Report(usize),
    /// The adapter is shutting down.
    Stopped,
    /// The read failed (for example the device was removed).
    Failed(String),
}

/// Manual-reset event that wakes every blocked HID reader at shutdown.
struct StopEvent(HANDLE);

// SAFETY: an event handle may be signalled and waited on from any thread.
unsafe impl Send for StopEvent {}
unsafe impl Sync for StopEvent {}

impl StopEvent {
    fn new() -> Result<Self, AdapterError> {
        // SAFETY: creates an unnamed event owned by the returned value.
        unsafe { CreateEventW(None, true, false, None) }
            .map(Self)
            .map_err(|err| {
                AdapterError::Transport(trf!(
                    "停止イベントを作成できません: {err}",
                    "Couldn't create the stop event: {err}"
                ))
            })
    }

    fn signal(&self) {
        // SAFETY: the handle is valid for the lifetime of `self`.
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by `self` and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Col01Session {
    handle: HANDLE,
    event: HANDLE,
    path: String,
    /// Read buffer size, at least `InputReportByteLength`.
    buffer_len: usize,
}

// SAFETY: the session owns its HANDLEs and is only ever used from the single
// HID worker thread that created it.
impl Col01Session {
    /// Wait for the next input report. A single overlapped read stays pending
    /// until a report arrives or `stop` is signalled; it is never cancelled and
    /// reissued on a timer.
    fn read_report(&self, buffer: &mut [u8], stop: &StopEvent) -> ReadOutcome {
        // SAFETY: `overlapped` and `buffer` outlive the request: every path
        // out of this function first waits for the I/O to finish.
        unsafe {
            let _ = ResetEvent(self.event);
            let mut overlapped = OVERLAPPED {
                hEvent: self.event,
                ..Default::default()
            };
            // `lpNumberOfBytesRead` must be null for overlapped reads; the
            // length comes from `GetOverlappedResult`.
            if let Err(err) = ReadFile(self.handle, Some(buffer), None, Some(&mut overlapped)) {
                if err.code() != ERROR_IO_PENDING.into() {
                    return ReadOutcome::Failed(err.to_string());
                }
                let wait = WaitForMultipleObjects(&[self.event, stop.0], false, INFINITE);
                if wait != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(self.handle, Some(&overlapped as *const _));
                    let mut transferred = 0u32;
                    let _ = GetOverlappedResult(self.handle, &overlapped, &mut transferred, true);
                    return if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        ReadOutcome::Stopped
                    } else {
                        ReadOutcome::Failed(format!("wait failed: {}", wait.0))
                    };
                }
            }
            let mut transferred = 0u32;
            match GetOverlappedResult(self.handle, &overlapped, &mut transferred, true) {
                Ok(()) if transferred > 0 => ReadOutcome::Report(transferred as usize),
                Ok(()) => ReadOutcome::Failed("empty report".to_string()),
                Err(err) => ReadOutcome::Failed(err.to_string()),
            }
        }
    }
}

impl Drop for Col01Session {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_invalid() {
                let _ = CloseHandle(self.handle);
            }
            if !self.event.is_invalid() {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

unsafe fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct PreparsedData(PHIDP_PREPARSED_DATA);

impl Drop for PreparsedData {
    fn drop(&mut self) {
        // SAFETY: the collection metadata returned this owned allocation.
        unsafe {
            let _ = HidD_FreePreparsedData(self.0);
        }
    }
}

impl PreparsedData {
    /// Which input report IDs contain Volume Increment. A report containing
    /// other Consumer Control usages alone cannot release the button.
    fn volume_increment_report_ids(&self, caps: &HIDP_CAPS) -> Vec<u8> {
        let mut count = caps.NumberInputButtonCaps;
        if count == 0 {
            return Vec::new();
        }
        let mut buttons = vec![HIDP_BUTTON_CAPS::default(); usize::from(count)];
        // SAFETY: the buffer holds NumberInputButtonCaps entries, and the
        // preparsed data and caps belong to this collection.
        let status = unsafe {
            HidP_GetSpecificButtonCaps(
                HidP_Input,
                COL01_USAGE_PAGE,
                0,
                VOLUME_INCREMENT_USAGE,
                buttons.as_mut_ptr(),
                &mut count,
                self.0,
            )
        };
        if status != HIDP_STATUS_SUCCESS {
            return Vec::new();
        }
        buttons.truncate(usize::from(count));
        buttons.iter().map(|button| button.ReportID).collect()
    }
}

/// Query the identity and parser data of an open HID collection.
unsafe fn query_collection_identity(
    handle: HANDLE,
) -> Option<(HIDD_ATTRIBUTES, HIDP_CAPS, PreparsedData)> {
    let mut attributes = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    if !HidD_GetAttributes(handle, &mut attributes).as_bool() {
        return None;
    }
    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    if !HidD_GetPreparsedData(handle, &mut preparsed).as_bool() || preparsed.0 == 0 {
        return None;
    }
    let preparsed = PreparsedData(preparsed);
    let mut caps = HIDP_CAPS::default();
    (HidP_GetCaps(preparsed.0, &mut caps) == HIDP_STATUS_SUCCESS)
        .then_some((attributes, caps, preparsed))
}

fn is_dji_consumer_control(attributes: &HIDD_ATTRIBUTES, caps: &HIDP_CAPS) -> bool {
    attributes.VendorID == DJI_VENDOR_ID
        && caps.UsagePage == COL01_USAGE_PAGE
        && caps.Usage == COL01_USAGE
        && caps.InputReportByteLength > 0
}

/// Identify a candidate via a zero-access handle before opening it for reads.
unsafe fn probe_consumer_control(path: &str) -> Option<bool> {
    let wide = wide_null(path);
    let handle = CreateFileW(
        PCWSTR(wide.as_ptr()),
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        None,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        HANDLE::default(),
    )
    .ok()?;
    let supported = query_collection_identity(handle).map(|(attributes, caps, preparsed)| {
        is_dji_consumer_control(&attributes, &caps)
            && !preparsed.volume_increment_report_ids(&caps).is_empty()
    });
    let _ = CloseHandle(handle);
    supported
}

struct ConsumerControlDecoder {
    preparsed: PreparsedData,
    volume_report_ids: Vec<u8>,
    usages: Vec<u16>,
    pressed_reports: BTreeSet<u8>,
    legacy_report_padding: bool,
}

impl ConsumerControlDecoder {
    fn new(preparsed: PreparsedData, caps: &HIDP_CAPS, device: smb_core::DeviceId) -> Option<Self> {
        let volume_report_ids = preparsed.volume_increment_report_ids(caps);
        // SAFETY: the parser data is live and belongs to this collection.
        let usage_capacity =
            unsafe { HidP_MaxUsageListLength(HidP_Input, COL01_USAGE_PAGE, preparsed.0) };
        if volume_report_ids.is_empty() || usage_capacity == 0 {
            return None;
        }
        Some(Self {
            preparsed,
            volume_report_ids,
            usages: vec![0; usage_capacity as usize],
            pressed_reports: BTreeSet::new(),
            legacy_report_padding: device.hid_button_verified_on_hardware(),
        })
    }

    fn rising_edge(&mut self, report: &mut [u8], len: usize) -> bool {
        if len != report.len() && !pad_legacy_report(report, len, self.legacy_report_padding) {
            return false;
        }
        let Some(&report_id) = report.first() else {
            return false;
        };
        if !self.volume_report_ids.contains(&report_id) {
            return false;
        }
        let mut count = self.usages.len() as u32;
        // SAFETY: report and usage storage both remain live during the call.
        let status = unsafe {
            HidP_GetUsages(
                HidP_Input,
                COL01_USAGE_PAGE,
                0,
                self.usages.as_mut_ptr(),
                &mut count,
                self.preparsed.0,
                report,
            )
        };
        if status != HIDP_STATUS_SUCCESS {
            return false;
        }
        let usages = self.usages.get(..count as usize);
        update_volume_increment_latch(&mut self.pressed_reports, report_id, usages)
    }
}

/// Some known receivers report two meaningful bytes in a three-byte HID
/// buffer. Normalise only that observed prefix to the parser's required size.
fn pad_legacy_report(report: &mut [u8], len: usize, known_receiver: bool) -> bool {
    if !known_receiver
        || len != 2
        || report.len() != 3
        || report[0] != COL01_REPORT_ID
        || !matches!(report[1], 0 | COL01_VOLUME_INCREMENT_PRESSED)
    {
        return false;
    }
    report[2] = 0;
    true
}

fn update_volume_increment_latch(
    pressed_reports: &mut BTreeSet<u8>,
    report_id: u8,
    usages: Option<&[u16]>,
) -> bool {
    let Some(usages) = usages else {
        return false;
    };
    if !usages.contains(&VOLUME_INCREMENT_USAGE) {
        pressed_reports.remove(&report_id);
        return false;
    }
    let rising = pressed_reports.is_empty();
    pressed_reports.insert(report_id);
    rising
}

/// What one HID lookup found among the present DJI HID collections.
#[derive(Default)]
struct HidLookup {
    /// Every present DJI HID collection path, whatever it is.
    present: BTreeSet<String>,
    /// DJI receiver COL01 (Usage Page `0x000C`, Usage `0x0001`) collections
    /// among the paths that had to be looked at.
    col01: Vec<String>,
    /// DJI HID collections that were looked at and are not COL01.
    other: Vec<String>,
}

/// Whether a present DJI HID collection still has to be opened and asked
/// what it is. A collection that already has a reader, or that was already
/// found to be something else, is not opened again.
fn needs_identity_query(path: &str, known: &BTreeSet<String>) -> bool {
    !known.contains(path)
}

/// Enumerate present DJI HID collections. Only a collection that is not in
/// `known` is opened (with zero desired access) and asked for its identity.
fn enumerate_col01_paths(known: &BTreeSet<String>) -> HidLookup {
    let mut out = HidLookup::default();
    unsafe {
        let hid_guid = HidD_GetHidGuid();
        let set = match SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            HWND::default(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) {
            Ok(set) => set,
            Err(_) => return out,
        };
        let mut index = 0u32;
        loop {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(set, None, &hid_guid, index, &mut iface).is_err() {
                break;
            }
            index += 1;
            let mut required = 0u32;
            let _ =
                SetupDiGetDeviceInterfaceDetailW(set, &iface, None, 0, Some(&mut required), None);
            if required == 0 {
                continue;
            }
            let words = (required as usize).div_ceil(size_of::<usize>());
            let mut buffer: Vec<usize> = vec![0; words];
            let detail = buffer.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(
                set,
                &iface,
                Some(detail),
                required,
                Some(&mut required),
                None,
            )
            .is_err()
            {
                continue;
            }
            let path_ptr = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
            let mut len = 0usize;
            while len < 4096 && *path_ptr.add(len) != 0 {
                len += 1;
            }
            let path = String::from_utf16_lossy(std::slice::from_raw_parts(path_ptr, len));
            if !is_dji_hid_path(&path) {
                continue;
            }
            out.present.insert(path.clone());
            if !needs_identity_query(&path, known) {
                continue;
            }
            let Some(is_col01) = probe_consumer_control(&path) else {
                // Not readable right now (for example still starting):
                // neither kind is remembered, so it is asked again later.
                continue;
            };
            if is_col01 {
                out.col01.push(path);
            } else {
                out.other.push(path);
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    out
}

fn open_col01_session(path: &str) -> Option<(Col01Session, ConsumerControlDecoder)> {
    unsafe {
        let wide = wide_null(path);
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
            HANDLE::default(),
        )
        .ok()?;
        if handle.is_invalid() {
            let _ = GetLastError();
            return None;
        }
        let event = match CreateEventW(None, true, false, None) {
            Ok(event) => event,
            Err(_) => {
                let _ = CloseHandle(handle);
                return None;
            }
        };
        let mut session = Col01Session {
            handle,
            event,
            path: path.to_string(),
            buffer_len: 0,
        };
        let (attributes, caps, preparsed) = query_collection_identity(handle)?;
        if !is_dji_consumer_control(&attributes, &caps) {
            return None;
        }
        let device = smb_core::DeviceId::new(attributes.VendorID, attributes.ProductID);
        let decoder = ConsumerControlDecoder::new(preparsed, &caps, device)?;
        session.buffer_len = usize::from(caps.InputReportByteLength);
        Some((session, decoder))
    }
}

// ---------------------------------------------------------------------------
// Worker threads
// ---------------------------------------------------------------------------

/// Read one receiver until it fails (unplug) or the adapter stops.
///
/// The lower link button is reported as `ShortPress` on the rising edge. How
/// the receiver reports a long (pairing) hold has not been measured on real
/// hardware yet, so a hold is not distinguished from a short press here.
fn reader_worker(
    session: Col01Session,
    mut decoder: ConsumerControlDecoder,
    state: Arc<Mutex<LiveState>>,
    stop: Arc<StopEvent>,
    gate: Arc<VolumeSuppressionGate>,
    signal: Arc<WakeSignal>,
) {
    // SAFETY: only raises the priority of the current thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut generation = 0u64;
    let mut buffer = vec![0u8; session.buffer_len];
    loop {
        match session.read_report(&mut buffer, &stop) {
            ReadOutcome::Report(len) => {
                // A resynchronisation while waiting drops the latched press.
                let current = state
                    .lock()
                    .map(|guard| guard.generation)
                    .unwrap_or_default();
                if current != generation {
                    generation = current;
                    decoder.pressed_reports.clear();
                }
                if decoder.rising_edge(&mut buffer, len) {
                    // Fastest path for the optional DJI volume-up suppression:
                    // arm one pulse the instant the Volume Increment edge is
                    // read, before the event is queued for the runtime loop.
                    // `arm` is lock-free and only arms while the gate policy
                    // says "suppress ON && master ON && Skydive effective" and
                    // the keystroke has not already passed the LL hook.
                    let _ = gate.arm(monotonic_now_ms());
                    if let Ok(mut guard) = state.lock() {
                        let timestamp_ms = guard.now_ms();
                        guard.push_button(RawButtonEvent {
                            rx_instance_id: session.path.clone(),
                            tx_slot: None,
                            button: ButtonKind::LowerLink,
                            action: RawButtonAction::ShortPress,
                            timestamp_ms,
                            evidence: EventEvidence::Hid,
                        });
                    }
                    wake(&state);
                }
            }
            ReadOutcome::Stopped => break,
            ReadOutcome::Failed(error) => {
                if let Ok(mut guard) = state.lock() {
                    guard.events.push_back(AdapterEvent::ProtocolUnknown {
                        rx_instance_id: Some(session.path.clone()),
                        detail: trf!(
                            "COL01 の読み取りが終了しました: {error}",
                            "Reading COL01 ended: {error}"
                        ),
                    });
                }
                break;
            }
        }
    }
    if let Ok(mut guard) = state.lock() {
        guard.disconnect(&session.path);
    }
    wake(&state);
    // The supervisor reaps this reader and looks the device up again, and the
    // Bulk worker re-evaluates which receiver is connected.
    signal.notify();
}

/// Keep one reader thread per connected DJI receiver.
///
/// The thread sleeps on `signal` and looks the HID devices up only when it is
/// woken (a device change reported by the application, a reader that ended)
/// or when the slow fallback interval has passed.
fn hid_supervisor(
    state: Arc<Mutex<LiveState>>,
    stop: Arc<AtomicBool>,
    signal: Arc<WakeSignal>,
    gate: Arc<VolumeSuppressionGate>,
    stop_event: Arc<StopEvent>,
) {
    let mut readers: BTreeMap<String, JoinHandle<()>> = BTreeMap::new();
    // DJI HID collections that were asked once and are not COL01.
    let mut other: BTreeSet<String> = BTreeSet::new();
    while !stop.load(Ordering::Relaxed) {
        // Taken before looking, so a change reported during the lookup makes
        // the wait below return at once.
        let seen = signal.generation();
        let finished: Vec<String> = readers
            .iter()
            .filter(|(_, handle)| handle.is_finished())
            .map(|(path, _)| path.clone())
            .collect();
        for path in finished {
            if let Some(handle) = readers.remove(&path) {
                let _ = handle.join();
            }
        }
        let mut known: BTreeSet<String> = readers.keys().cloned().collect();
        known.extend(other.iter().cloned());
        let lookup = enumerate_col01_paths(&known);
        other.extend(lookup.other);
        // A collection that is gone is asked again when it comes back.
        other.retain(|path| lookup.present.contains(path));
        let mut opened = false;
        for path in lookup.col01 {
            let Some((session, decoder)) = open_col01_session(&path) else {
                continue;
            };
            if let Ok(mut guard) = state.lock() {
                guard.connect(path.clone());
            }
            wake(&state);
            opened = true;
            let (reader_state, reader_stop, reader_gate, reader_signal) = (
                Arc::clone(&state),
                Arc::clone(&stop_event),
                Arc::clone(&gate),
                Arc::clone(&signal),
            );
            match thread::Builder::new()
                .name("smb-live-hid-reader".to_string())
                .spawn(move || {
                    reader_worker(
                        session,
                        decoder,
                        reader_state,
                        reader_stop,
                        reader_gate,
                        reader_signal,
                    )
                }) {
                Ok(handle) => {
                    readers.insert(path, handle);
                }
                Err(_) => {
                    if let Ok(mut guard) = state.lock() {
                        guard.disconnect(&path);
                    }
                }
            }
        }
        if opened {
            // The Bulk worker waits for exactly this.
            signal.notify();
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        signal.wait(seen, Some(HID_ENUMERATE_INTERVAL));
    }
    for (_, handle) in readers {
        let _ = handle.join();
    }
}

/// What the Bulk worker does after a lookup that found no usable interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BulkWait {
    /// Sleep until a device change is reported. Nothing is looked up again
    /// in the meantime.
    UntilDeviceChange,
    /// The lookup itself failed: try once more after this pause (or earlier
    /// on a device change).
    RetryAfter(Duration),
}

/// `None` when the interface is ready to be opened.
///
/// A receiver whose Bulk interface is not bound to WinUSB (the ordinary
/// zero-driver setup) or that is not there stays like that until a device
/// change: the driver is never touched from here, and binding or unplugging
/// it is a device change. Looking again on a timer would only enumerate
/// every device of the machine over and over.
fn wait_after_probe(status: &BulkAccessStatus) -> Option<BulkWait> {
    match status {
        BulkAccessStatus::Ready(_) => None,
        BulkAccessStatus::EnumerationFailed(_) => {
            Some(BulkWait::RetryAfter(BULK_ENUMERATION_RETRY_DELAY))
        }
        _ => Some(BulkWait::UntilDeviceChange),
    }
}

/// After a Bulk session ended with an error: a few paced retries, then wait
/// for a device change like everything else.
fn wait_after_session_error(signal: &WakeSignal, seen: u64, retries_left: &mut u32) {
    let changed = if *retries_left > 0 {
        *retries_left -= 1;
        signal.wait(seen, Some(BULK_REPROBE_DELAY))
    } else {
        signal.wait(seen, None)
    };
    if changed {
        *retries_left = BULK_SESSION_RETRIES;
    }
}

fn drain_commands(commands: &CommandReceiver<AllowlistedCommandFrame>) {
    while commands.try_recv().is_ok() {}
}

/// Passive Bulk monitoring of the one connected receiver, when its interface
/// is already bound to WinUSB. `probe` is [`probe_bulk_access`] outside tests.
fn bulk_worker(
    state: Arc<Mutex<LiveState>>,
    stop: Arc<AtomicBool>,
    signal: Arc<WakeSignal>,
    commands: CommandReceiver<AllowlistedCommandFrame>,
    probe: impl Fn() -> BulkAccessStatus,
) {
    let mut buffer = vec![0u8; BULK_READ_BUFFER_LEN];
    let mut session_seq: u16 = 0x0100;
    let mut session_retries = BULK_SESSION_RETRIES;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // Taken before looking at anything, so a change reported meanwhile
        // makes the next wait return at once.
        let seen = signal.generation();
        let Some((active_rx, generation)) = state.lock().ok().and_then(|guard| {
            guard
                .sole_rx()
                .map(|active_rx| (active_rx, guard.generation))
        }) else {
            // Frames are only sent while exactly one receiver is connected.
            drain_commands(&commands);
            if signal.wait(seen, None) {
                session_retries = BULK_SESSION_RETRIES;
            }
            continue;
        };
        // Already bound to WinUSB? If not, never touch the driver: stay in
        // zero-driver HID-only mode until a device change is reported.
        let interface = match probe() {
            BulkAccessStatus::Ready(interface) => interface,
            other => {
                drain_commands(&commands);
                let changed = match wait_after_probe(&other) {
                    Some(BulkWait::RetryAfter(delay)) => signal.wait(seen, Some(delay)),
                    Some(BulkWait::UntilDeviceChange) | None => signal.wait(seen, None),
                };
                if changed {
                    session_retries = BULK_SESSION_RETRIES;
                }
                continue;
            }
        };
        let mut reader = match WinUsbBulkReader::open(&interface) {
            Ok(reader) => reader,
            Err(_) => {
                wait_after_session_error(&signal, seen, &mut session_retries);
                continue;
            }
        };
        // The only command sent automatically is the allow-listed, read-only
        // Get version request (so the RX model can be classified honestly).
        let get_version = build_get_version_v2(session_seq);
        session_seq = session_seq.wrapping_add(1).max(0x0100);
        let _ = reader.send_allowlisted(&get_version);
        let mut monitor = BulkMonitor::new(active_rx.clone());
        let mut failed = false;
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let still_active = state
                .lock()
                .map(|guard| {
                    // A resynchronisation restarts the monitor so it reports
                    // the current transmitters again.
                    guard.generation == generation
                        && guard.sole_rx().as_deref() == Some(active_rx.as_str())
                })
                .unwrap_or(false);
            if !still_active {
                break;
            }
            while let Ok(frame) = commands.try_recv() {
                let _ = reader.send_allowlisted(&frame);
            }
            match reader.read_bulk(&mut buffer) {
                Ok(Some(filled)) if filled > 0 => {
                    session_retries = BULK_SESSION_RETRIES;
                    let now_ms = state.lock().map(|guard| guard.now_ms()).unwrap_or_default();
                    let step = monitor.feed(&buffer[..filled], now_ms);
                    if let Ok(mut guard) = state.lock() {
                        guard.push_bulk_events(&active_rx, step.events);
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    // Bulk link dropped (or the interface stopped answering).
                    // Do not fabricate a receiver disconnect: the HID worker
                    // owns receiver presence. Retry later.
                    failed = true;
                    break;
                }
            }
        }
        drop(reader);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if failed {
            wait_after_session_error(&signal, seen, &mut session_retries);
        }
        // Otherwise the receiver set or the generation changed: look again
        // right away (with no receiver the next round sleeps on the signal).
    }
}

// ---------------------------------------------------------------------------
// LiveReceiverAdapter
// ---------------------------------------------------------------------------

/// Real-hardware [`ReceiverAdapter`] combining zero-driver HID COL01 press
/// detection with optional passive WinUSB Bulk telemetry.
pub struct LiveReceiverAdapter {
    state: Arc<Mutex<LiveState>>,
    stop: Arc<AtomicBool>,
    commands: Mutex<Option<CommandSender<AllowlistedCommandFrame>>>,
    gate: Arc<VolumeSuppressionGate>,
    signal: Arc<WakeSignal>,
    stop_event: Arc<StopEvent>,
    hid_thread: Option<JoinHandle<()>>,
    bulk_thread: Option<JoinHandle<()>>,
}

impl LiveReceiverAdapter {
    /// Start the HID and Bulk reader threads with a private suppression gate.
    pub fn start() -> Result<Self, AdapterError> {
        Self::start_with_gate(Arc::new(VolumeSuppressionGate::new()))
    }

    /// Start the HID and Bulk reader threads sharing the given suppression
    /// gate, so the runtime and the HID reader observe the same atomic policy
    /// and pulse state.
    pub fn start_with_gate(gate: Arc<VolumeSuppressionGate>) -> Result<Self, AdapterError> {
        Self::start_readers(gate, true)
    }

    /// Use just shared, read-only HID input. No Bulk session or sender exists.
    pub fn start_hid_only(gate: Arc<VolumeSuppressionGate>) -> Result<Self, AdapterError> {
        Self::start_readers(gate, false)
    }

    fn start_readers(
        gate: Arc<VolumeSuppressionGate>,
        enable_bulk: bool,
    ) -> Result<Self, AdapterError> {
        let state = Arc::new(Mutex::new(LiveState::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let hid_state = Arc::clone(&state);
        let hid_stop = Arc::clone(&stop);
        let hid_gate = Arc::clone(&gate);
        let signal = Arc::new(WakeSignal::default());
        let hid_signal = Arc::clone(&signal);
        let stop_event = Arc::new(StopEvent::new()?);
        let hid_stop_event = Arc::clone(&stop_event);
        let hid_thread = thread::Builder::new()
            .name("smb-live-hid".to_string())
            .spawn(move || {
                hid_supervisor(hid_state, hid_stop, hid_signal, hid_gate, hid_stop_event)
            })
            .map_err(|err| {
                AdapterError::Transport(trf!(
                    "HID 監視スレッドを起動できません: {err}",
                    "Couldn't start the HID monitor thread: {err}"
                ))
            })?;

        let (commands, bulk_thread) = if enable_bulk {
            let (command_tx, command_rx) = mpsc::channel();
            let bulk_state = Arc::clone(&state);
            let bulk_stop = Arc::clone(&stop);
            let bulk_signal = Arc::clone(&signal);
            let bulk_thread = match thread::Builder::new()
                .name("smb-live-bulk".to_string())
                .spawn(move || {
                    bulk_worker(
                        bulk_state,
                        bulk_stop,
                        bulk_signal,
                        command_rx,
                        probe_bulk_access,
                    )
                }) {
                Ok(handle) => handle,
                Err(err) => {
                    stop.store(true, Ordering::Relaxed);
                    stop_event.signal();
                    signal.notify();
                    let _ = hid_thread.join();
                    return Err(AdapterError::Transport(trf!(
                        "Bulk 監視スレッドを起動できません: {err}",
                        "Couldn't start the Bulk monitor thread: {err}"
                    )));
                }
            };
            (Some(command_tx), Some(bulk_thread))
        } else {
            (None, None)
        };

        Ok(Self {
            state,
            stop,
            commands: Mutex::new(commands),
            gate,
            signal,
            stop_event,
            hid_thread: Some(hid_thread),
            bulk_thread,
        })
    }
}

impl ReceiverAdapter for LiveReceiverAdapter {
    type Error = AdapterError;

    fn drain_events(&mut self) -> Result<Vec<AdapterEvent>, Self::Error> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(guard.take_events())
    }

    fn transmit(&mut self, frame: &AllowlistedCommandFrame) -> Result<(), Self::Error> {
        // Only AllowlistedCommandFrame values can reach this method. Forward
        // them to the Bulk worker, which sends them only while a WinUSB-bound
        // session is active; otherwise they are dropped (documented).
        if let Some(sender) = self
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            let _ = sender.send(frame.clone());
        }
        Ok(())
    }

    fn rescan(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reannounce();
        self.refresh_devices();
        wake(&self.state);
    }

    fn refresh_devices(&mut self) {
        // Wakes the HID lookup and the Bulk worker: both sleep until a device
        // change is reported here (or a reader ends).
        self.signal.notify();
    }

    fn set_waker(&mut self, waker: EventWaker) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .waker = Some(waker);
        // Events queued before registration would otherwise wait for a tick.
        wake(&self.state);
    }

    fn volume_suppression_gate(&self) -> Option<Arc<VolumeSuppressionGate>> {
        Some(Arc::clone(&self.gate))
    }
}

impl Drop for LiveReceiverAdapter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stop_event.signal();
        self.signal.notify();
        self.commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = self.hid_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.bulk_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive the real overlapped read loop with a named pipe standing in for
    /// the HID handle.
    #[test]
    fn a_pending_read_delivers_reports_and_ends_on_stop_or_removal() {
        use windows::Win32::Storage::FileSystem::{WriteFile, PIPE_ACCESS_OUTBOUND};
        use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_MESSAGE, PIPE_WAIT};

        let name = format!(r"\\.\pipe\smb-col01-test-{}", std::process::id());
        // SAFETY: a private pipe whose both ends are owned by this test.
        let (server, session) = unsafe {
            let wide = wide_null(&name);
            let server = CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_OUTBOUND,
                PIPE_TYPE_MESSAGE | PIPE_WAIT,
                1,
                64,
                64,
                0,
                None,
            );
            assert!(!server.is_invalid());
            let session = Col01Session {
                handle: CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ.0,
                    FILE_SHARE_READ,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    HANDLE::default(),
                )
                .expect("open pipe client"),
                event: CreateEventW(None, true, false, None).expect("event"),
                path: name.clone(),
                buffer_len: 64,
            };
            (server, session)
        };
        let send = |bytes: &[u8]| {
            let mut written = 0u32;
            // SAFETY: the server handle stays open until closed below.
            unsafe { WriteFile(server, Some(bytes), Some(&mut written), None) }.expect("write");
        };
        let stop = Arc::new(StopEvent::new().expect("stop event"));
        let mut buffer = vec![0u8; session.buffer_len];
        let mut pressed = false;

        // Buffered before the read, then arriving long after it was issued.
        send(&[0x06, 0x01]);
        assert!(matches!(
            session.read_report(&mut buffer, &stop),
            ReadOutcome::Report(2)
        ));
        assert!(decode_col01_report(&buffer[..2], &mut pressed));
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(500));
                send(&[0x06, 0x00]);
            });
            assert!(matches!(
                session.read_report(&mut buffer, &stop),
                ReadOutcome::Report(2)
            ));
        });
        assert_eq!(&buffer[..2], &[0x06, 0x00]);

        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                stop.signal();
            });
            assert!(matches!(
                session.read_report(&mut buffer, &stop),
                ReadOutcome::Stopped
            ));
        });

        // SAFETY: closing the server end simulates device removal.
        unsafe { CloseHandle(server) }.expect("close server");
        let running = StopEvent::new().expect("event");
        assert!(matches!(
            session.read_report(&mut buffer, &running),
            ReadOutcome::Failed(_)
        ));
    }

    #[test]
    fn volume_increment_edges_ignore_repeat_and_unrelated_reports() {
        let mut held = BTreeSet::new();
        let volume_up = [VOLUME_INCREMENT_USAGE];
        let volume_down = [0x00EA];
        assert!(!update_volume_increment_latch(
            &mut held,
            9,
            Some(&volume_down)
        ));
        assert!(update_volume_increment_latch(
            &mut held,
            9,
            Some(&volume_up)
        ));
        assert!(!update_volume_increment_latch(&mut held, 9, None));
        assert!(!update_volume_increment_latch(
            &mut held,
            4,
            Some(&volume_down)
        ));
        assert!(!update_volume_increment_latch(
            &mut held,
            9,
            Some(&volume_up)
        ));
        assert!(!update_volume_increment_latch(&mut held, 9, Some(&[])));
        assert!(update_volume_increment_latch(
            &mut held,
            9,
            Some(&volume_up)
        ));
    }

    #[test]
    fn consumer_control_filter_uses_vendor_and_usage_instead_of_product_id() {
        let mut caps = HIDP_CAPS {
            UsagePage: COL01_USAGE_PAGE,
            Usage: COL01_USAGE,
            InputReportByteLength: 3,
            ..Default::default()
        };
        let mut id = HIDD_ATTRIBUTES {
            VendorID: DJI_VENDOR_ID,
            ..Default::default()
        };
        for pid in [0x4015, 0x4011, 0x4115, 0x4010, 0x42FE] {
            id.ProductID = pid;
            assert!(is_dji_consumer_control(&id, &caps));
        }
        id.VendorID = 0x1234;
        assert!(!is_dji_consumer_control(&id, &caps));
        id.VendorID = DJI_VENDOR_ID;
        caps.Usage = 0x02;
        assert!(!is_dji_consumer_control(&id, &caps));
    }

    #[test]
    fn short_legacy_prefix_is_only_normalised_for_verified_hardware() {
        let mut report = [0x06, 0x01, 0xA5];
        assert!(!pad_legacy_report(&mut report, 2, false));
        assert!(!pad_legacy_report(&mut report, 1, true));
        assert!(pad_legacy_report(&mut report, 2, true));
        assert_eq!(report, [0x06, 0x01, 0]);
        assert!(pad_legacy_report(&mut [0x06, 0x00, 0xFF], 2, true));
        assert!(!pad_legacy_report(&mut [0x07, 0x01, 0], 2, true));
    }

    #[test]
    fn decode_col01_rising_edge_only() {
        let mut pressed = false;
        assert!(decode_col01_report(&[0x06, 0x01], &mut pressed));
        assert!(pressed);
        // Held button: repeated reports must not re-fire.
        assert!(!decode_col01_report(&[0x06, 0x01], &mut pressed));
        assert!(pressed);
        // Release.
        assert!(!decode_col01_report(&[0x06, 0x00], &mut pressed));
        assert!(!pressed);
        // Next press fires again.
        assert!(decode_col01_report(&[0x06, 0x01], &mut pressed));
    }

    #[test]
    fn decode_col01_ignores_other_reports_and_short_buffers() {
        let mut pressed = false;
        assert!(!decode_col01_report(&[], &mut pressed));
        assert!(!decode_col01_report(&[0x06], &mut pressed));
        assert!(!decode_col01_report(&[0x07, 0x01], &mut pressed));
        assert!(!decode_col01_report(&[0x06, 0x02], &mut pressed));
        assert!(!pressed);
    }

    #[test]
    fn decode_col01_release_from_other_report_does_not_clear_latch() {
        let mut held = true;
        assert!(!decode_col01_report(&[0x02, 0x00], &mut held));
        assert!(held);
        assert!(!decode_col01_report(&[0x06, 0x00], &mut held));
        assert!(!held);
    }

    #[test]
    fn dji_path_filter_matches_only_vid_2ca3_token() {
        assert!(is_dji_hid_path(
            r"\\?\hid#vid_2ca3&pid_4015&mi_03&col01#7&abcdef"
        ));
        assert!(is_dji_hid_path(
            r"\\?\HID#VID_2CA3&PID_4115&MI_05&COL01#7&1234"
        ));
        assert!(!is_dji_hid_path(
            r"\\?\hid#vid_046d&pid_c52b&col01#7&abcdef"
        ));
        assert!(!is_dji_hid_path(
            r"\\?\hid#vid_2ca30&pid_4015&col01#7&abcdef"
        ));
        assert!(!is_dji_hid_path("vid_2ca3"));
    }

    #[test]
    fn retarget_event_rewrites_receiver_and_observation_ids() {
        let event = AdapterEvent::TransmitterSnapshot {
            rx_instance_id: "bulk-passive".to_string(),
            rx_serial: Some("0123456789ABCD".to_string()),
            observations: vec![sample_observation("bulk-passive")],
        };
        match retarget_event(event, "hid-rx-path") {
            AdapterEvent::TransmitterSnapshot {
                rx_instance_id,
                observations,
                ..
            } => {
                assert_eq!(rx_instance_id, "hid-rx-path");
                assert_eq!(observations.len(), 1);
                assert_eq!(observations[0].rx_instance_id, "hid-rx-path");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let info = AdapterEvent::ReceiverInfo(crate::adapter::ReceiverInfo {
            rx_instance_id: "bulk-passive".to_string(),
            model: crate::duml::ReceiverModel::Unknown,
            hardware_name: None,
            product_name: None,
            firmware: None,
        });
        match retarget_event(info, "hid-rx-path") {
            AdapterEvent::ReceiverInfo(info) => assert_eq!(info.rx_instance_id, "hid-rx-path"),
            other => panic!("unexpected event: {other:?}"),
        }

        let audio = AdapterEvent::AudioRouting {
            rx_instance_id: "bulk-passive".to_string(),
            status: smb_core::mode::AudioRoutingStatus::Unverified,
        };
        match retarget_event(audio, "hid-rx-path") {
            AdapterEvent::AudioRouting { rx_instance_id, .. } => {
                assert_eq!(rx_instance_id, "hid-rx-path")
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn two_receivers_are_both_tracked_and_bulk_is_not_attributed() {
        let mut state = LiveState::new();
        state.connect("rx-a".to_string());
        assert_eq!(state.sole_rx().as_deref(), Some("rx-a"));
        state.connect("rx-b".to_string());
        assert_eq!(state.sole_rx(), None);
        state.take_events();
        state.push_bulk_events(
            "rx-a",
            vec![AdapterEvent::AudioRouting {
                rx_instance_id: "rx-a".to_string(),
                status: smb_core::mode::AudioRoutingStatus::MonoMixed,
            }],
        );
        assert!(state.take_events().is_empty());
    }

    #[test]
    fn reannounce_reissues_every_receiver_and_drops_stale_presses() {
        let mut state = LiveState::new();
        state.connect("rx-a".to_string());
        state.push_button(RawButtonEvent {
            rx_instance_id: "rx-a".to_string(),
            tx_slot: None,
            button: ButtonKind::LowerLink,
            action: RawButtonAction::ShortPress,
            timestamp_ms: 1,
            evidence: EventEvidence::Hid,
        });
        state.reannounce();
        let events = state.take_events();
        assert_eq!(state.generation, 1);
        assert!(!events
            .iter()
            .any(|event| matches!(event, AdapterEvent::Button(_))));
        assert!(matches!(
            events[events.len() - 2..],
            [
                AdapterEvent::ReceiverDisconnected { .. },
                AdapterEvent::ReceiverConnected { .. }
            ]
        ));
    }

    #[test]
    fn a_known_collection_is_not_opened_and_asked_again() {
        // Collections with a running reader and collections already found to
        // be something else are known: only a new path is opened and asked.
        let known = BTreeSet::from(["open-col01".to_string(), "known-col02".to_string()]);
        assert!(!needs_identity_query("open-col01", &known));
        assert!(!needs_identity_query("known-col02", &known));
        assert!(needs_identity_query("new-path", &known));
        assert!(needs_identity_query("open-col01", &BTreeSet::new()));
    }

    fn unbound_status() -> BulkAccessStatus {
        use crate::bulk::{parse_usb_interface_id, BulkTarget, UnboundGuidance};
        let instance = r"USB\VID_2CA3&PID_4015&MI_04\6&ABCDEF&0&0004";
        BulkAccessStatus::DriverNotBound(Box::new(UnboundGuidance {
            target: BulkTarget::StandardRx,
            id: parse_usb_interface_id(instance).expect("usb id"),
            device_instance_id: instance.to_string(),
            service: None,
            problem_code: Some(28),
            problem: "CM_PROB_FAILED_INSTALL (no driver installed)".to_string(),
            audio_interface_present: true,
        }))
    }

    #[test]
    fn an_unbound_or_absent_interface_waits_for_a_device_change_not_for_a_timer() {
        assert_eq!(
            wait_after_probe(&unbound_status()),
            Some(BulkWait::UntilDeviceChange)
        );
        assert_eq!(
            wait_after_probe(&BulkAccessStatus::NoSupportedDevice),
            Some(BulkWait::UntilDeviceChange)
        );
        // Only a failed lookup is tried again by itself, and slowly.
        assert_eq!(
            wait_after_probe(&BulkAccessStatus::EnumerationFailed("x".to_string())),
            Some(BulkWait::RetryAfter(BULK_ENUMERATION_RETRY_DELAY))
        );
        assert!(BULK_ENUMERATION_RETRY_DELAY >= Duration::from_secs(30));
        assert!(HID_ENUMERATE_INTERVAL >= Duration::from_secs(5));
    }

    #[test]
    fn the_wake_signal_does_not_lose_a_change_and_times_out_without_one() {
        let signal = WakeSignal::default();
        let seen = signal.generation();
        // Nothing changed: the wait ends by its time limit.
        let started = Instant::now();
        assert!(!signal.wait(seen, Some(Duration::from_millis(60))));
        assert!(started.elapsed() >= Duration::from_millis(50));
        // A change before the wait starts is not lost.
        signal.notify();
        let started = Instant::now();
        assert!(signal.wait(seen, None));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_ne!(signal.generation(), seen);
    }

    /// Run the Bulk worker with a counting lookup that always reports
    /// `status`, with one receiver connected.
    fn run_bulk_worker_with(
        status: BulkAccessStatus,
    ) -> (
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<WakeSignal>,
        Arc<AtomicBool>,
        JoinHandle<()>,
    ) {
        let state = Arc::new(Mutex::new(LiveState::new()));
        state.lock().unwrap().connect("hid-rx".to_string());
        let stop = Arc::new(AtomicBool::new(false));
        let signal = Arc::new(WakeSignal::default());
        let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (_command_tx, command_rx) = mpsc::channel();
        let (worker_stop, worker_signal, worker_probes) =
            (Arc::clone(&stop), Arc::clone(&signal), Arc::clone(&probes));
        let handle = thread::spawn(move || {
            // Keeps the command channel open for the life of the worker.
            let _command_tx = _command_tx;
            bulk_worker(state, worker_stop, worker_signal, command_rx, move || {
                worker_probes.fetch_add(1, Ordering::SeqCst);
                status.clone()
            });
        });
        (probes, signal, stop, handle)
    }

    fn wait_for_probes(probes: &std::sync::atomic::AtomicUsize, wanted: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while probes.load(Ordering::SeqCst) < wanted && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_unbound_bulk_interface_is_looked_up_once_until_a_device_change() {
        let (probes, signal, stop, handle) = run_bulk_worker_with(unbound_status());
        wait_for_probes(&probes, 1);
        // Well past the old 1.5 s re-probe delay: still the one lookup.
        thread::sleep(Duration::from_millis(1_800));
        assert_eq!(probes.load(Ordering::SeqCst), 1);

        // A reported device change causes exactly one more lookup.
        signal.notify();
        wait_for_probes(&probes, 2);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(probes.load(Ordering::SeqCst), 2);

        // Shutdown wakes the sleeping worker at once.
        stop.store(true, Ordering::Relaxed);
        signal.notify();
        let started = Instant::now();
        handle.join().expect("bulk worker");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(probes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn without_a_receiver_nothing_is_looked_up_at_all() {
        let state = Arc::new(Mutex::new(LiveState::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let signal = Arc::new(WakeSignal::default());
        let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (command_tx, command_rx) = mpsc::channel();
        let (worker_stop, worker_signal, worker_probes) =
            (Arc::clone(&stop), Arc::clone(&signal), Arc::clone(&probes));
        let handle = thread::spawn(move || {
            bulk_worker(state, worker_stop, worker_signal, command_rx, move || {
                worker_probes.fetch_add(1, Ordering::SeqCst);
                BulkAccessStatus::NoSupportedDevice
            });
        });
        thread::sleep(Duration::from_millis(300));
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        stop.store(true, Ordering::Relaxed);
        signal.notify();
        handle.join().expect("bulk worker");
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        drop(command_tx);
    }

    #[test]
    fn live_state_only_emits_while_connected() {
        let mut state = LiveState::new();
        // Unsolicited button before connect is dropped.
        state.push_button(RawButtonEvent {
            rx_instance_id: "hid-rx".to_string(),
            tx_slot: None,
            button: ButtonKind::LowerLink,
            action: RawButtonAction::ShortPress,
            timestamp_ms: 1,
            evidence: EventEvidence::Hid,
        });
        assert!(state.take_events().is_empty());

        state.connect("hid-rx".to_string());
        state.push_button(RawButtonEvent {
            rx_instance_id: "hid-rx".to_string(),
            tx_slot: None,
            button: ButtonKind::LowerLink,
            action: RawButtonAction::ShortPress,
            timestamp_ms: 2,
            evidence: EventEvidence::Hid,
        });
        // Bulk events for another receiver are ignored.
        state.push_bulk_events(
            "other-rx",
            vec![AdapterEvent::AudioRouting {
                rx_instance_id: "other-rx".to_string(),
                status: smb_core::mode::AudioRoutingStatus::MonoMixed,
            }],
        );
        let events = state.take_events();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], AdapterEvent::ReceiverConnected { .. }));
        assert!(matches!(events[1], AdapterEvent::Button(_)));

        state.disconnect("hid-rx");
        let events = state.take_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            AdapterEvent::ReceiverDisconnected { .. }
        ));
    }
}
