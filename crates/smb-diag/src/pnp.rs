//! Read-only PnP device inventory for DJI (VID 0x2CA3) devices.
//!
//! Uses SetupAPI enumeration plus Configuration Manager status queries. Only
//! registry properties and device status are read; nothing is written,
//! restarted, enabled, disabled or removed.

use serde::Serialize;
use std::mem::size_of;
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::*;

use smb_core::parse_device_id;

const DJI_VID_TOKEN: &str = "VID_2CA3";

/// A single PnP device node related to DJI.
#[derive(Debug, Clone, Serialize)]
pub struct PnpDeviceInfo {
    pub instance_id: String,
    pub role: String,
    pub kind: String,
    pub friendly_name: Option<String>,
    pub device_desc: Option<String>,
    pub class: Option<String>,
    pub service: Option<String>,
    pub manufacturer: Option<String>,
    pub location_information: Option<String>,
    pub hardware_ids: Vec<String>,
    pub compatible_ids: Vec<String>,
    pub status_ok: bool,
    pub has_problem: bool,
    pub problem_code: Option<u32>,
    pub problem_name: Option<String>,
}

/// Full PnP probe result, including a summary for the expected sub-functions.
#[derive(Debug, Clone, Serialize)]
pub struct PnpProbe {
    pub devices: Vec<PnpDeviceInfo>,
    pub expected: Vec<ExpectedRoleStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExpectedRoleStatus {
    pub role: String,
    pub description: String,
    pub present: bool,
    pub instance_ids: Vec<String>,
    pub problems: Vec<String>,
}

fn problem_name(code: u32) -> &'static str {
    match code {
        0 => "CM_PROB_NONE",
        1 => "CM_PROB_NOT_CONFIGURED",
        2 => "CM_PROB_DEVLOADER_FAILED",
        3 => "CM_PROB_OUT_OF_MEMORY?",
        4 => "CM_PROB_ENTRY_IS_WRONG_TYPE",
        5 => "CM_PROB_LACKED_ARBITRATOR",
        6 => "CM_PROB_BOOT_CONFIG_CONFLICT",
        7 => "CM_PROB_FAILED_FILTER",
        8 => "CM_PROB_DEVLOADER_NOT_FOUND",
        9 => "CM_PROB_INVALID_DATA",
        10 => "CM_PROB_FAILED_START",
        11 => "CM_PROB_LIAR",
        12 => "CM_PROB_NORMAL_CONFLICT",
        13 => "CM_PROB_NOT_VERIFIED",
        14 => "CM_PROB_NEED_RESTART",
        15 => "CM_PROB_REINSTALL",
        16 => "CM_PROB_REGISTRY",
        17 => "CM_PROB_VXDLDR",
        18 => "CM_PROB_WILL_BE_REMOVED",
        19 => "CM_PROB_DISABLED?",
        20 => "CM_PROB_DEVLOADER_NOT_READY?",
        21 => "CM_PROB_DEVICE_NOT_THERE?",
        22 => "CM_PROB_DISABLED",
        23 => "CM_PROB_DEVLOADER_NOT_READY",
        24 => "CM_PROB_DEVICE_NOT_THERE",
        25 => "CM_PROB_MOVED",
        26 => "CM_PROB_STOPPED",
        27 => "CM_PROB_NO_VALID_LOG_CONF",
        28 => "CM_PROB_FAILED_INSTALL (Code 28: no driver installed)",
        29 => "CM_PROB_HARDWARE_DISABLED",
        30 => "CM_PROB_CANT_SHARE_IRQ",
        31 => "CM_PROB_FAILED_ADD",
        32 => "CM_PROB_DISABLED_SERVICE",
        33 => "CM_PROB_TRANSLATION_FAILED",
        34 => "CM_PROB_NO_SOFTCONFIG",
        35 => "CM_PROB_BIOS_TABLE",
        36 => "CM_PROB_IRQ_TRANSLATION_FAILED",
        37 => "CM_PROB_FAILED_DRIVER_ENTRY",
        38 => "CM_PROB_DRIVER_FAILED_PRIOR_UNLOAD",
        39 => "CM_PROB_DRIVER_FAILED_LOAD",
        40 => "CM_PROB_DRIVER_SERVICE_KEY_INVALID",
        41 => "CM_PROB_LEGACY_SERVICE_NO_DEVICES",
        42 => "CM_PROB_DUPLICATE_DEVICE",
        43 => "CM_PROB_FAILED_POST_START",
        44 => "CM_PROB_HALTED",
        45 => "CM_PROB_PHANTOM",
        46 => "CM_PROB_WAITING_ON_DEPENDENCY",
        47 => "CM_PROB_HELD_FOR_EJECT",
        48 => "CM_PROB_DRIVER_BLOCKED",
        49 => "CM_PROB_REGISTRY_TOO_LARGE",
        50 => "CM_PROB_SETPROPERTIES_FAILED",
        51 => "CM_PROB_WAITING_ON_DEPENDENCY?",
        52 => "CM_PROB_UNSIGNED_DRIVER",
        53 => "CM_PROB_DEVICE_RESET?",
        54 => "CM_PROB_DEVICE_RESET",
        55 => "CM_PROB_CONSOLE_LOCKED",
        56 => "CM_PROB_NEED_CLASS_CONFIG",
        57 => "CM_PROB_GUEST_ASSIGNMENT_FAILED",
        _ => "CM_PROB_UNKNOWN",
    }
}

fn utf16_bytes_to_strings(bytes: &[u8]) -> Vec<String> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let mut out = Vec::new();
    let mut current: Vec<u16> = Vec::new();
    for &u in &units {
        if u == 0 {
            if !current.is_empty() {
                out.push(String::from_utf16_lossy(&current));
                current.clear();
            }
        } else {
            current.push(u);
        }
    }
    if !current.is_empty() {
        out.push(String::from_utf16_lossy(&current));
    }
    out
}

fn utf16_units_to_string(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

unsafe fn registry_property(
    set: HDEVINFO,
    dev: &SP_DEVINFO_DATA,
    prop: SETUP_DI_REGISTRY_PROPERTY,
) -> Option<Vec<u8>> {
    let mut required = 0u32;
    let _ = SetupDiGetDeviceRegistryPropertyW(set, dev, prop, None, None, Some(&mut required));
    if required == 0 {
        return None;
    }
    let mut buf = vec![0u8; required as usize];
    let mut got = 0u32;
    match SetupDiGetDeviceRegistryPropertyW(set, dev, prop, None, Some(&mut buf), Some(&mut got)) {
        Ok(()) => {
            buf.truncate(got as usize);
            Some(buf)
        }
        Err(_) => None,
    }
}

unsafe fn property_string(
    set: HDEVINFO,
    dev: &SP_DEVINFO_DATA,
    prop: SETUP_DI_REGISTRY_PROPERTY,
) -> Option<String> {
    registry_property(set, dev, prop).and_then(|b| utf16_bytes_to_strings(&b).into_iter().next())
}

fn classify_role(instance_id: &str) -> String {
    let upper = instance_id.to_ascii_uppercase();
    if upper.starts_with("HID\\") {
        "HID collection".to_string()
    } else if upper.contains("&MI_00") {
        "MI_00 HID".to_string()
    } else if upper.contains("&MI_01") {
        "MI_01 Audio".to_string()
    } else if upper.contains("&MI_02") {
        "MI_02".to_string()
    } else if upper.contains("&MI_03") {
        "MI_03".to_string()
    } else if upper.contains("&MI_04") {
        "MI_04 com.dji.mic".to_string()
    } else if upper.contains("&MI_05") {
        "MI_05 iAP Interface".to_string()
    } else if upper.starts_with("USB\\") {
        "USB parent".to_string()
    } else {
        "other".to_string()
    }
}

/// Enumerate all present PnP device nodes whose instance id contains
/// `VID_2CA3`, plus their status/problem codes. Strictly read-only.
pub fn probe_pnp() -> Result<PnpProbe, String> {
    unsafe {
        let set = SetupDiGetClassDevsW(
            None,
            PCWSTR::null(),
            HWND::default(),
            DIGCF_PRESENT | DIGCF_ALLCLASSES,
        )
        .map_err(|e| format!("SetupDiGetClassDevsW failed: {e}"))?;

        let mut devices: Vec<PnpDeviceInfo> = Vec::new();
        let mut index = 0u32;
        loop {
            let mut dev: SP_DEVINFO_DATA = std::mem::zeroed();
            dev.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiEnumDeviceInfo(set, index, &mut dev).is_err() {
                break;
            }
            index += 1;

            let mut id_buf = vec![0u16; 512];
            let mut required = 0u32;
            let instance_id = match SetupDiGetDeviceInstanceIdW(
                set,
                &dev,
                Some(&mut id_buf),
                Some(&mut required),
            ) {
                Ok(()) => utf16_units_to_string(&id_buf),
                Err(_) if required as usize > id_buf.len() => {
                    let mut big = vec![0u16; required as usize];
                    match SetupDiGetDeviceInstanceIdW(set, &dev, Some(&mut big), None) {
                        Ok(()) => utf16_units_to_string(&big),
                        Err(_) => continue,
                    }
                }
                Err(_) => continue,
            };

            if !instance_id.to_ascii_uppercase().contains(DJI_VID_TOKEN) {
                continue;
            }

            let friendly_name = property_string(set, &dev, SPDRP_FRIENDLYNAME);
            let device_desc = property_string(set, &dev, SPDRP_DEVICEDESC);
            let class = property_string(set, &dev, SPDRP_CLASS);
            let service = property_string(set, &dev, SPDRP_SERVICE);
            let manufacturer = property_string(set, &dev, SPDRP_MFG);
            let location_information = property_string(set, &dev, SPDRP_LOCATION_INFORMATION);
            let hardware_ids = registry_property(set, &dev, SPDRP_HARDWAREID)
                .map(|b| utf16_bytes_to_strings(&b))
                .unwrap_or_default();
            let compatible_ids = registry_property(set, &dev, SPDRP_COMPATIBLEIDS)
                .map(|b| utf16_bytes_to_strings(&b))
                .unwrap_or_default();

            let mut status_ok = false;
            let mut has_problem = false;
            let mut problem_code = None;
            let mut problem_name_value = None;

            let wide: Vec<u16> = instance_id
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut devinst = 0u32;
            let cr = CM_Locate_DevNodeW(
                &mut devinst,
                PCWSTR(wide.as_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            );
            if cr == CR_SUCCESS {
                let mut status = CM_DEVNODE_STATUS_FLAGS(0);
                let mut problem = CM_PROB(0);
                let cr2 = CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0);
                if cr2 == CR_SUCCESS {
                    has_problem = (status.0 & DN_HAS_PROBLEM.0) != 0;
                    status_ok = !has_problem;
                    problem_code = Some(problem.0);
                    problem_name_value = Some(problem_name(problem.0).to_string());
                }
            }

            let kind = parse_device_id(&instance_id)
                .map(|d| d.kind.label().to_string())
                .unwrap_or_else(|| "unrecognised".to_string());

            devices.push(PnpDeviceInfo {
                role: classify_role(&instance_id),
                kind,
                instance_id,
                friendly_name,
                device_desc,
                class,
                service,
                manufacturer,
                location_information,
                hardware_ids,
                compatible_ids,
                status_ok,
                has_problem,
                problem_code,
                problem_name: problem_name_value,
            });
        }

        let _ = SetupDiDestroyDeviceInfoList(set);

        devices.sort_by(|a, b| {
            a.instance_id
                .to_ascii_lowercase()
                .cmp(&b.instance_id.to_ascii_lowercase())
        });

        let expected = build_expected(&devices);

        Ok(PnpProbe { devices, expected })
    }
}

fn build_expected(devices: &[PnpDeviceInfo]) -> Vec<ExpectedRoleStatus> {
    let roles: [(&str, &str, &str); 4] = [
        (
            "MI_00 HID",
            "&MI_00",
            "HID control collections (COL01/COL02/COL03/COL04)",
        ),
        (
            "MI_01 Audio",
            "&MI_01",
            "USB Audio capture endpoint (Windows \"Wireless Mic Rx\")",
        ),
        (
            "MI_04 com.dji.mic",
            "&MI_04",
            "Vendor control interface (expected: driver not installed, Code 28)",
        ),
        (
            "MI_05 iAP Interface",
            "&MI_05",
            "iAP vendor interface (expected: driver not installed, Code 28)",
        ),
    ];
    roles
        .iter()
        .map(|(role, token, description)| {
            let matching: Vec<&PnpDeviceInfo> = devices
                .iter()
                .filter(|d| {
                    let upper = d.instance_id.to_ascii_uppercase();
                    upper.starts_with("USB\\") && upper.contains(token)
                })
                .collect();
            let problems = matching
                .iter()
                .filter(|d| d.has_problem)
                .filter_map(|d| {
                    d.problem_code
                        .map(|code| format!("{}: {}", d.instance_id, problem_name(code)))
                })
                .collect();
            ExpectedRoleStatus {
                role: (*role).to_string(),
                description: (*description).to_string(),
                present: !matching.is_empty(),
                instance_ids: matching.iter().map(|d| d.instance_id.clone()).collect(),
                problems,
            }
        })
        .collect()
}

/// Render a human-readable PnP section for `smb-diag probe`.
pub fn render_pnp(probe: &PnpProbe) -> String {
    let mut out = String::new();
    out.push_str("PnP devices (VID_2CA3, present devices only; read-only)\n");
    if probe.devices.is_empty() {
        out.push_str("  (no DJI PnP devices found)\n");
        return out;
    }
    for d in &probe.devices {
        out.push_str(&format!("  [{}] {}\n", d.role, d.instance_id));
        if let Some(name) = d.friendly_name.as_ref().or(d.device_desc.as_ref()) {
            out.push_str(&format!("      name: {name}\n"));
        }
        if let Some(c) = &d.class {
            out.push_str(&format!("      class: {c}\n"));
        }
        if let Some(s) = &d.service {
            out.push_str(&format!("      service: {s}\n"));
        }
        if let Some(m) = &d.manufacturer {
            out.push_str(&format!("      manufacturer: {m}\n"));
        }
        if let Some(l) = &d.location_information {
            out.push_str(&format!("      location: {l}\n"));
        }
        if !d.hardware_ids.is_empty() {
            out.push_str(&format!(
                "      hardware ids: {}\n",
                d.hardware_ids.join(" | ")
            ));
        }
        if !d.compatible_ids.is_empty() {
            out.push_str(&format!(
                "      compatible ids: {}\n",
                d.compatible_ids.join(" | ")
            ));
        }
        if let Some(code) = d.problem_code {
            out.push_str(&format!(
                "      status: {} (problem code {} = {})\n",
                if d.has_problem { "PROBLEM" } else { "OK" },
                code,
                d.problem_name.as_deref().unwrap_or("unknown")
            ));
        } else {
            out.push_str("      status: unknown (CM_Get_DevNode_Status unavailable)\n");
        }
    }
    out.push_str("\nExpected DJI sub-functions:\n");
    for e in &probe.expected {
        let state = if e.present { "present" } else { "NOT FOUND" };
        out.push_str(&format!("  {}: {} ({})\n", e.role, state, e.description));
        for id in &e.instance_ids {
            out.push_str(&format!("      {id}\n"));
        }
        for p in &e.problems {
            out.push_str(&format!("      problem: {p}\n"));
        }
    }
    out
}
