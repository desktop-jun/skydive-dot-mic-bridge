//! Read-only Windows Raw Input monitoring for DJI (VID 0x2CA3) HID devices.
//!
//! Creates a hidden top-level window and registers for raw HID input with
//! `RIDEV_INPUTSINK`. The registration list includes generic keyboard, mouse
//! and consumer-control usages so that any raw input arriving from those
//! collections can be observed and attributed to its device path. Events
//! whose device path does not contain `VID_2CA3` are counted as non-DJI and
//! never printed as DJI reports.

use std::ffi::c_void;
use std::mem::size_of;
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS_NAME: &str = "smb_diag_rawinput_wnd";
const WINDOW_NAME: &str = "smb-diag raw input monitor";

/// Usages we attempt to register. The first four are the DJI top-level
/// collections (COL01..COL04); keyboard/mouse/system-control are included so
/// non-DJI traffic can be recognised and counted.
const CANDIDATE_USAGES: [(u16, u16, &str); 7] = [
    (0x0C, 0x01, "Consumer Control (DJI COL01)"),
    (0x0B, 0x01, "Telephony (DJI COL02)"),
    (0xFF90, 0x01, "Vendor 0xFF90 (DJI COL03)"),
    (0xFF82, 0x01, "Vendor 0xFF82 (DJI COL04)"),
    (0x01, 0x06, "Generic Desktop Keyboard (non-DJI)"),
    (0x01, 0x02, "Generic Desktop Mouse (non-DJI)"),
    (0x01, 0x80, "Generic Desktop System Control (non-DJI)"),
];

#[derive(Debug, Clone)]
pub struct RawUsageRegistration {
    pub usage_page: u16,
    pub usage: u16,
    pub label: &'static str,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RawInputReport {
    pub device_path: String,
    #[allow(dead_code)]
    pub is_dji: bool,
    pub col_label: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Debug, Default, Clone)]
pub struct RawInputCounters {
    pub total: u64,
    pub dji: u64,
    pub non_dji: u64,
    pub non_hid: u64,
}

pub struct RawInputMonitor {
    hwnd: HWND,
    hinstance: HINSTANCE,
    class_name: Vec<u16>,
    registrations: Vec<RawUsageRegistration>,
    window_created: bool,
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn utf16z_to_string(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

fn col_label_from_path(path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    let idx = lower.find("&col")?;
    let rest = &lower[idx + 4..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(format!("COL{}", digits))
    }
}

impl RawInputMonitor {
    /// Create the hidden window and register for raw input. Returns an error
    /// only if the window itself cannot be created; individual registration
    /// failures are recorded in `registrations()`.
    pub fn new() -> Result<Self, String> {
        unsafe {
            let module =
                GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
            let hinstance = HINSTANCE(module.0);

            let class_wide: Vec<u16> = CLASS_NAME
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let window_wide: Vec<u16> = WINDOW_NAME
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: HICON::default(),
                hCursor: HCURSOR::default(),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH::default(),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: PCWSTR(class_wide.as_ptr()),
                hIconSm: HICON::default(),
            };

            let atom = RegisterClassExW(&wc);
            if atom == 0 {
                return Err(format!(
                    "RegisterClassExW failed: {}",
                    windows::core::Error::from_win32()
                ));
            }

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_wide.as_ptr()),
                PCWSTR(window_wide.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                HWND::default(),
                HMENU::default(),
                hinstance,
                None,
            );
            if hwnd.0 == 0 {
                let err = windows::core::Error::from_win32();
                let _ = UnregisterClassW(PCWSTR(class_wide.as_ptr()), hinstance);
                return Err(format!("CreateWindowExW failed: {err}"));
            }

            let mut monitor = RawInputMonitor {
                hwnd,
                hinstance,
                class_name: class_wide,
                registrations: Vec::new(),
                window_created: true,
            };

            for (page, usage, label) in CANDIDATE_USAGES {
                let device = RAWINPUTDEVICE {
                    usUsagePage: page,
                    usUsage: usage,
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                };
                let res = RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32);
                monitor.registrations.push(RawUsageRegistration {
                    usage_page: page,
                    usage,
                    label,
                    ok: res.is_ok(),
                    error: res.err().map(|e| e.to_string()),
                });
            }

            Ok(monitor)
        }
    }

    pub fn registrations(&self) -> &[RawUsageRegistration] {
        &self.registrations
    }

    /// Pump pending window messages and collect raw input reports that
    /// arrived since the last call.
    pub fn pump(&self, out: &mut Vec<RawInputReport>, counters: &mut RawInputCounters) {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_INPUT {
                    self.handle_wm_input(msg.lParam, out, counters);
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe fn handle_wm_input(
        &self,
        lparam: LPARAM,
        out: &mut Vec<RawInputReport>,
        counters: &mut RawInputCounters,
    ) {
        let hraw = HRAWINPUT(lparam.0);
        let header_size = size_of::<RAWINPUTHEADER>() as u32;
        let mut size: u32 = 0;
        let probe = GetRawInputData(hraw, RID_INPUT, None, &mut size, header_size);
        if probe == u32::MAX || size == 0 {
            return;
        }
        let words = (size as usize).div_ceil(size_of::<u64>());
        let mut buf: Vec<u64> = vec![0; words];
        let mut got = size;
        let copied = GetRawInputData(
            hraw,
            RID_INPUT,
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut got,
            header_size,
        );
        if copied == u32::MAX || got == 0 {
            return;
        }
        let raw = &*(buf.as_ptr() as *const RAWINPUT);
        if raw.header.dwType != RIM_TYPEHID.0 {
            counters.total += 1;
            counters.non_hid += 1;
            return;
        }

        let path = raw_input_device_name(raw.header.hDevice).unwrap_or_default();
        let upper = path.to_ascii_uppercase();
        let is_dji = upper.contains("VID_2CA3");

        counters.total += 1;
        if !is_dji {
            counters.non_dji += 1;
            return;
        }
        counters.dji += 1;

        let size_hid = raw.data.hid.dwSizeHid as usize;
        let count = raw.data.hid.dwCount as usize;
        let total = size_hid.saturating_mul(count);
        if size_hid == 0 || total == 0 {
            return;
        }
        let data_ptr = raw.data.hid.bRawData.as_ptr();
        let data = std::slice::from_raw_parts(data_ptr, total).to_vec();
        let col_label = col_label_from_path(&path);
        out.push(RawInputReport {
            device_path: path,
            is_dji,
            col_label,
            data,
        });
    }
}

impl Drop for RawInputMonitor {
    fn drop(&mut self) {
        unsafe {
            // Remove raw input registrations for this window.
            for reg in &self.registrations {
                if reg.ok {
                    let device = RAWINPUTDEVICE {
                        usUsagePage: reg.usage_page,
                        usUsage: reg.usage,
                        dwFlags: RIDEV_REMOVE,
                        hwndTarget: HWND::default(),
                    };
                    let _ = RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32);
                }
            }
            if self.window_created {
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(PCWSTR(self.class_name.as_ptr()), self.hinstance);
            }
        }
    }
}

unsafe fn raw_input_device_name(hdevice: HANDLE) -> Option<String> {
    let mut chars: u32 = 0;
    let _ = GetRawInputDeviceInfoW(hdevice, RIDI_DEVICENAME, None, &mut chars);
    if chars == 0 {
        return None;
    }
    let mut buf = vec![0u16; chars as usize + 1];
    let copied = GetRawInputDeviceInfoW(
        hdevice,
        RIDI_DEVICENAME,
        Some(buf.as_mut_ptr() as *mut c_void),
        &mut chars,
    );
    if copied == u32::MAX || copied == 0 {
        return None;
    }
    Some(utf16z_to_string(&buf))
}
