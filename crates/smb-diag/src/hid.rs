//! Read-only HID enumeration and report decoding for DJI receivers (VID 0x2CA3).
//!
//! Everything in this module is strictly read-only:
//! * collection enumeration opens the device with desired access `0` (attributes,
//!   strings and preparsed data only);
//! * the only other access used is [`open_read_only`] (`GENERIC_READ` with
//!   `FILE_SHARE_READ | FILE_SHARE_WRITE`) to monitor input reports;
//! * no output reports, feature reports or vendor commands are ever written.

use std::ffi::c_void;
use std::mem::size_of;

use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetManufacturerString,
    HidD_GetPreparsedData, HidD_GetProductString, HidD_GetSerialNumberString, HidP_GetButtonCaps,
    HidP_GetCaps, HidP_GetUsages, HidP_GetValueCaps, HidP_Input, HIDD_ATTRIBUTES, HIDP_BUTTON_CAPS,
    HIDP_CAPS, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{CloseHandle, BOOLEAN, GENERIC_READ, HANDLE, HWND};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use smb_core::{DeviceId, DJI_VENDOR_ID};
use smb_dji::live::{COL01_USAGE, COL01_USAGE_PAGE, VOLUME_INCREMENT_USAGE};

/// DJI vendor id (duplicated here for display emphasis).
pub const DJI_VID: u16 = DJI_VENDOR_ID;

/// Summary of a HID top-level collection suitable for diagnostics output.
#[derive(Debug, Clone, Serialize)]
pub struct HidCollectionInfo {
    /// Device interface path (`\\?\hid#vid_2ca3&pid_4015&...`).
    pub path: String,
    /// Collection label derived from the path (`COL01` ...), if present.
    pub col_label: Option<String>,
    /// USB vendor id.
    pub vendor_id: u16,
    /// USB product id.
    pub product_id: u16,
    /// USB device version (bcdDevice).
    pub version_number: u16,
    /// HID manufacturer string.
    pub manufacturer: Option<String>,
    /// HID product string.
    pub product: Option<String>,
    /// HID serial number string (masked in `export-report`).
    pub serial: Option<String>,
    /// Top-level usage page.
    pub usage_page: u16,
    /// Top-level usage.
    pub usage: u16,
    /// Input report length in bytes (including Report ID).
    pub input_report_len: u16,
    /// Output report length in bytes.
    pub output_report_len: u16,
    /// Feature report length in bytes.
    pub feature_report_len: u16,
    /// Number of input button caps reported by the HID parser.
    pub input_button_caps: u16,
    /// Whether the Consumer Control collection advertises Volume Increment input.
    pub consumer_volume_increment: bool,
    /// Number of input value caps reported by the HID parser.
    pub input_value_caps: u16,
    /// Whether the collection could be opened with `GENERIC_READ` (monitoring).
    pub open_readonly_ok: bool,
    /// Error text of the read-only open attempt, when it failed.
    pub open_readonly_error: Option<String>,
}

/// One button capability of a HID collection.
#[derive(Debug, Clone, Copy)]
pub struct ButtonCap {
    /// Report ID this button cap belongs to.
    pub report_id: u8,
    /// Usage page of the button usage(s).
    pub usage_page: u16,
    /// Link collection index.
    pub link_collection: u16,
}

/// An opened (zero-access) DJI HID collection with parsed capabilities.
pub struct HidCollection {
    /// Diagnostic summary (without open-readonly state).
    pub info: HidCollectionInfo,
    /// NUL-terminated UTF-16 device interface path.
    pub path_wide: Vec<u16>,
    /// Pre-parsed data handle used for report decoding.
    pub preparsed: PHIDP_PREPARSED_DATA,
    /// Zero-access file handle backing `preparsed`.
    pub zero_handle: HANDLE,
    /// HID capabilities (report lengths, usage page, ...).
    pub caps: HIDP_CAPS,
    /// Input button capabilities.
    pub button_caps: Vec<ButtonCap>,
    /// Report IDs used by input value caps (for report-ID detection).
    #[allow(dead_code)]
    pub value_report_ids: Vec<u8>,
    /// Whether input reports start with a Report ID byte.
    pub uses_report_ids: bool,
}

impl Drop for HidCollection {
    fn drop(&mut self) {
        unsafe {
            if self.preparsed.0 != 0 {
                let _ = HidD_FreePreparsedData(self.preparsed);
                self.preparsed = PHIDP_PREPARSED_DATA(0);
            }
            if !self.zero_handle.is_invalid() {
                let _ = CloseHandle(self.zero_handle);
                self.zero_handle = HANDLE(0);
            }
        }
    }
}

impl HidCollection {
    /// Decode the button usages that are set in an input report.
    ///
    /// `report` is the raw report received from `ReadFile` or Raw Input,
    /// including the Report ID byte when the collection uses report IDs.
    pub fn decode_report(&self, report: &[u8]) -> Vec<(u16, u16)> {
        let mut found: Vec<(u16, u16)> = Vec::new();
        if report.is_empty() {
            return found;
        }
        let report_id = if self.uses_report_ids { report[0] } else { 0 };
        let need = (self.caps.InputReportByteLength as usize).max(report.len());
        let mut groups: Vec<(u16, u16)> = Vec::new();
        for cap in &self.button_caps {
            if cap.report_id != report_id {
                continue;
            }
            let key = (cap.usage_page, cap.link_collection);
            if !groups.contains(&key) {
                groups.push(key);
            }
        }
        for (usage_page, link_collection) in groups {
            let mut buf = vec![0u8; need];
            buf[..report.len()].copy_from_slice(report);
            let mut usages = vec![0u16; 256];
            let mut usage_len: u32 = usages.len() as u32;
            let status = unsafe {
                HidP_GetUsages(
                    HidP_Input,
                    usage_page,
                    link_collection,
                    usages.as_mut_ptr(),
                    &mut usage_len,
                    self.preparsed,
                    &mut buf,
                )
            };
            if status == HIDP_STATUS_SUCCESS {
                let count = (usage_len as usize).min(usages.len());
                for &usage in &usages[..count] {
                    let pair = (usage_page, usage);
                    if !found.contains(&pair) {
                        found.push(pair);
                    }
                }
            }
        }
        found
    }
}

/// Extract the `COLxx` label from a device interface path such as
/// `...&mi_00&col03#...`.
pub fn col_label_from_path(path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    let idx = lower.find("&col")?;
    let digits: String = lower[idx + 4..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(format!("COL{:0>2}", digits))
    }
}

/// Fallback collection label from a top-level usage page.
pub fn col_label_from_usage_page(usage_page: u16) -> &'static str {
    match usage_page {
        0x000C => "COL01",
        0x000B => "COL02",
        0xFF90 => "COL03",
        0xFF82 => "COL04",
        _ => "COL??",
    }
}

/// Open a HID device interface path with zero access (read attributes only).
unsafe fn open_zero_access(path_wide: &[u16]) -> Option<HANDLE> {
    CreateFileW(
        PCWSTR(path_wide.as_ptr()),
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        None,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        HANDLE::default(),
    )
    .ok()
}

/// Open a HID collection with `GENERIC_READ` so input reports can be read.
///
/// No write access is requested; the file is shared for read/write so other
/// consumers (and Windows itself) keep working.
pub fn open_read_only(path_wide: &[u16]) -> Result<HANDLE, String> {
    unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        )
        .map_err(|e| format!("0x{:08X}", e.code().0 as u32))
    }
}

type HidStringFn = unsafe fn(HANDLE, *mut c_void, u32) -> BOOLEAN;

/// Query a HID string descriptor (manufacturer/product/serial) into a Rust string.
unsafe fn query_hid_string(handle: HANDLE, func: HidStringFn) -> Option<String> {
    let mut buf = [0u16; 256];
    let ok = func(
        handle,
        buf.as_mut_ptr() as *mut c_void,
        (buf.len() * 2) as u32,
    );
    if !ok.as_bool() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if end == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// Enumerate all present HID top-level collections whose USB vendor id is
/// `VID 0x2CA3` (DJI).
///
/// The returned collections have been opened with zero access to read their
/// capabilities; `open_readonly_ok` is left `false` until [`open_read_only`]
/// is attempted by the caller (probe/watch).
pub fn enumerate_dji_hid() -> Result<Vec<HidCollection>, String> {
    let mut out: Vec<HidCollection> = Vec::new();
    unsafe {
        let hid_guid = HidD_GetHidGuid();
        let set: HDEVINFO = SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            HWND::default(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .map_err(|e| format!("SetupDiGetClassDevsW failed: 0x{:08X}", e.code().0 as u32))?;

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
            let mut detail_buf: Vec<usize> = vec![0; words];
            let detail = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &iface, Some(detail), required, None, None)
                .is_err()
            {
                continue;
            }
            let path_ptr = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
            let max_units = (required as usize) / 2;
            let mut len = 0usize;
            while len < max_units && *path_ptr.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                continue;
            }
            let path = String::from_utf16_lossy(std::slice::from_raw_parts(path_ptr, len));
            let path_wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

            let Some(zero_handle) = open_zero_access(&path_wide) else {
                continue;
            };
            let mut attrs = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            if !HidD_GetAttributes(zero_handle, &mut attrs).as_bool() || attrs.VendorID != DJI_VID {
                let _ = CloseHandle(zero_handle);
                continue;
            }

            let mut preparsed = PHIDP_PREPARSED_DATA::default();
            if !HidD_GetPreparsedData(zero_handle, &mut preparsed).as_bool() {
                let _ = CloseHandle(zero_handle);
                continue;
            }
            let mut caps = HIDP_CAPS::default();
            if HidP_GetCaps(preparsed, &mut caps) != HIDP_STATUS_SUCCESS {
                let _ = HidD_FreePreparsedData(preparsed);
                let _ = CloseHandle(zero_handle);
                continue;
            }

            // Input button caps.
            let mut button_caps: Vec<ButtonCap> = Vec::new();
            let mut consumer_volume_increment = false;
            if caps.NumberInputButtonCaps > 0 {
                let mut raw =
                    vec![HIDP_BUTTON_CAPS::default(); caps.NumberInputButtonCaps as usize];
                let mut len_caps = caps.NumberInputButtonCaps;
                let st = HidP_GetButtonCaps(HidP_Input, raw.as_mut_ptr(), &mut len_caps, preparsed);
                if st == HIDP_STATUS_SUCCESS {
                    for bc in raw.iter().take(len_caps as usize) {
                        if caps.UsagePage == COL01_USAGE_PAGE
                            && caps.Usage == COL01_USAGE
                            && bc.UsagePage == COL01_USAGE_PAGE
                        {
                            // IsRange selects the initialized union member.
                            consumer_volume_increment |= if bc.IsRange.as_bool() {
                                let range = bc.Anonymous.Range;
                                (range.UsageMin..=range.UsageMax).contains(&VOLUME_INCREMENT_USAGE)
                            } else {
                                bc.Anonymous.NotRange.Usage == VOLUME_INCREMENT_USAGE
                            };
                        }
                        // Ranges and single usages share the same usage page and
                        // report id, which is all we need for HidP_GetUsages.
                        button_caps.push(ButtonCap {
                            report_id: bc.ReportID,
                            usage_page: bc.UsagePage,
                            link_collection: bc.LinkCollection,
                        });
                    }
                }
            }

            // Input value caps: we only need report ids / count for diagnostics.
            let mut value_report_ids: Vec<u8> = Vec::new();
            if caps.NumberInputValueCaps > 0 {
                let mut raw = vec![HIDP_VALUE_CAPS::default(); caps.NumberInputValueCaps as usize];
                let mut len_caps = caps.NumberInputValueCaps;
                let st = HidP_GetValueCaps(HidP_Input, raw.as_mut_ptr(), &mut len_caps, preparsed);
                if st == HIDP_STATUS_SUCCESS {
                    for vc in raw.iter().take(len_caps as usize) {
                        if !value_report_ids.contains(&vc.ReportID) {
                            value_report_ids.push(vc.ReportID);
                        }
                    }
                }
            }

            let uses_report_ids = button_caps.iter().any(|c| c.report_id != 0)
                || value_report_ids.iter().any(|&id| id != 0);

            let info = HidCollectionInfo {
                col_label: col_label_from_path(&path),
                path: path.clone(),
                vendor_id: attrs.VendorID,
                product_id: attrs.ProductID,
                version_number: attrs.VersionNumber,
                manufacturer: query_hid_string(zero_handle, HidD_GetManufacturerString::<HANDLE>),
                product: query_hid_string(zero_handle, HidD_GetProductString::<HANDLE>),
                serial: query_hid_string(zero_handle, HidD_GetSerialNumberString::<HANDLE>),
                usage_page: caps.UsagePage,
                usage: caps.Usage,
                input_report_len: caps.InputReportByteLength,
                output_report_len: caps.OutputReportByteLength,
                feature_report_len: caps.FeatureReportByteLength,
                input_button_caps: caps.NumberInputButtonCaps,
                consumer_volume_increment,
                input_value_caps: caps.NumberInputValueCaps,
                open_readonly_ok: false,
                open_readonly_error: None,
            };

            out.push(HidCollection {
                info,
                path_wide,
                preparsed,
                zero_handle,
                caps,
                button_caps,
                value_report_ids,
                uses_report_ids,
            });
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }

    out.sort_by(|a, b| {
        let key = |c: &HidCollection| {
            (
                c.info
                    .col_label
                    .clone()
                    .unwrap_or_else(|| col_label_from_usage_page(c.info.usage_page).to_string()),
                c.info.usage_page,
                c.info.usage,
                c.info.path.to_ascii_lowercase(),
            )
        };
        key(a).cmp(&key(b))
    });
    Ok(out)
}

/// Diagnostic probe of DJI HID collections: enumerate the collections and
/// attempt a read-only open of each one (closed again immediately) to record
/// whether it is directly readable. Strictly read-only.
pub fn probe_hid() -> Result<Vec<HidCollectionInfo>, String> {
    let mut cols = enumerate_dji_hid()?;
    for col in cols.iter_mut() {
        match open_read_only(&col.path_wide) {
            Ok(h) => {
                col.info.open_readonly_ok = true;
                col.info.open_readonly_error = None;
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
            Err(e) => {
                col.info.open_readonly_ok = false;
                col.info.open_readonly_error = Some(e);
            }
        }
    }
    Ok(cols.into_iter().map(|c| c.info.clone()).collect())
}

/// Render a human-readable HID section for `smb-diag probe`.
pub fn render_hid(infos: &[HidCollectionInfo]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "DJI HID collections (VID 0x2CA3): {} found",
        infos.len()
    );
    if infos.is_empty() {
        let _ = writeln!(out, "  (no DJI HID collections found)");
        return out;
    }
    for info in infos {
        let label = info
            .col_label
            .clone()
            .unwrap_or_else(|| col_label_from_usage_page(info.usage_page).to_string());
        let _ = writeln!(out, "  {}: {}", label, info.path);
        let _ = writeln!(
            out,
            "      VID={:04X} PID={:04X} version=0x{:04X}",
            info.vendor_id, info.product_id, info.version_number
        );
        let _ = writeln!(
            out,
            "      usage page=0x{:04X} usage=0x{:04X}",
            info.usage_page, info.usage
        );
        if info.consumer_volume_increment {
            let id = DeviceId::new(info.vendor_id, info.product_id);
            let support = if id.hid_button_verified_on_hardware() {
                "DJI Mic Mini 2S receiver (button verified on hardware)"
            } else {
                "DJI compatible receiver (HID 0x00E9, hardware operation unverified)"
            };
            let _ = writeln!(out, "      Skydive + Dot Mic Bridge: {support}");
        }
        let _ = writeln!(
            out,
            "      report lengths: input={} output={} feature={}",
            info.input_report_len, info.output_report_len, info.feature_report_len
        );
        let _ = writeln!(
            out,
            "      input caps: button={} value={}",
            info.input_button_caps, info.input_value_caps
        );
        let _ = writeln!(
            out,
            "      manufacturer={:?} product={:?} serial={:?}",
            info.manufacturer.as_deref().unwrap_or(""),
            info.product.as_deref().unwrap_or(""),
            info.serial.as_deref().unwrap_or("")
        );
        let _ = writeln!(
            out,
            "      open read-only (GENERIC_READ, shared): {}",
            if info.open_readonly_ok {
                "OK".to_string()
            } else {
                format!(
                    "FAILED (error={})",
                    info.open_readonly_error.as_deref().unwrap_or("unknown")
                )
            }
        );
    }
    out
}

/// Read one input report from an opened HID handle (blocking).
///
/// `buffer` should be at least `InputReportByteLength` bytes. Returns the
/// number of bytes read.
pub fn read_input_report(handle: HANDLE, buffer: &mut [u8]) -> Result<usize, String> {
    let mut read: u32 = 0;
    unsafe {
        ReadFile(handle, Some(buffer), Some(&mut read), None)
            .map_err(|e| format!("0x{:08X}", e.code().0 as u32))?;
    }
    Ok(read as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn col_label_from_hid_path() {
        let path = r"\\?\hid#vid_2ca3&pid_4015&mi_00&col03#7&1a2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(col_label_from_path(path).as_deref(), Some("COL03"));
        assert_eq!(
            col_label_from_path(r"\\?\hid#vid_2ca3&pid_4015&mi_00&col01#x").as_deref(),
            Some("COL01")
        );
        assert_eq!(
            col_label_from_path(r"\\?\hid#vid_2ca3&pid_4015&mi_00#x"),
            None
        );
    }

    #[test]
    fn col_label_from_usage_page_fallback() {
        assert_eq!(col_label_from_usage_page(0x000C), "COL01");
        assert_eq!(col_label_from_usage_page(0x000B), "COL02");
        assert_eq!(col_label_from_usage_page(0xFF90), "COL03");
        assert_eq!(col_label_from_usage_page(0xFF82), "COL04");
        assert_eq!(col_label_from_usage_page(0x0001), "COL??");
    }

    #[test]
    fn dji_vendor_id_matches_core() {
        assert_eq!(DJI_VID, 0x2CA3);
    }
}
