//! Read-only Windows audio capture endpoint inventory.
//!
//! Uses the Core Audio MMDevice API through COM. Only getters are called:
//! endpoints and properties are read, no default device is changed and no
//! property is written.

use serde::Serialize;
use std::ffi::c_void;
use windows::core::{GUID, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_DeviceInterface_FriendlyName, PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::Shell::PropertiesSystem::*;

const ALL_DEVICE_STATES: u32 = DEVICE_STATE_ACTIVE.0
    | DEVICE_STATE_DISABLED.0
    | DEVICE_STATE_NOTPRESENT.0
    | DEVICE_STATE_UNPLUGGED.0;

#[derive(Debug, Clone, Serialize)]
pub struct AudioFormatInfo {
    pub source: String,
    pub format_tag: u16,
    pub format_tag_name: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub valid_bits_per_sample: Option<u16>,
    pub channel_mask: Option<u32>,
    pub block_align: u16,
    pub avg_bytes_per_sec: u32,
    pub sub_format: Option<String>,
    pub sub_format_name: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioEndpointInfo {
    pub id: String,
    pub friendly_name: Option<String>,
    pub device_desc: Option<String>,
    pub interface_name: Option<String>,
    pub state: u32,
    pub state_name: String,
    pub is_dji: bool,
    pub is_default_console: bool,
    pub is_default_multimedia: bool,
    pub is_default_communications: bool,
    pub device_format: Option<AudioFormatInfo>,
    pub mix_format: Option<AudioFormatInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DefaultCaptureInfo {
    pub console: Option<String>,
    pub multimedia: Option<String>,
    pub communications: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioProbe {
    pub endpoints: Vec<AudioEndpointInfo>,
    pub defaults: DefaultCaptureInfo,
    pub dji_endpoint_present: bool,
    pub dji_is_default_console: bool,
    pub dji_is_default_multimedia: bool,
    pub dji_is_default_communications: bool,
}

fn state_name(state: u32) -> String {
    let mut names = Vec::new();
    if state & DEVICE_STATE_ACTIVE.0 != 0 {
        names.push("ACTIVE");
    }
    if state & DEVICE_STATE_DISABLED.0 != 0 {
        names.push("DISABLED");
    }
    if state & DEVICE_STATE_NOTPRESENT.0 != 0 {
        names.push("NOTPRESENT");
    }
    if state & DEVICE_STATE_UNPLUGGED.0 != 0 {
        names.push("UNPLUGGED");
    }
    if names.is_empty() {
        format!("UNKNOWN(0x{state:X})")
    } else {
        names.join("|")
    }
}

fn format_tag_name(tag: u16) -> String {
    match tag {
        0x0001 => "PCM".to_string(),
        0x0003 => "IEEE_FLOAT".to_string(),
        0xFFFE => "EXTENSIBLE".to_string(),
        other => format!("0x{other:04X}"),
    }
}

fn guid_hyphenated(g: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

fn sub_format_name(guid: &str) -> Option<&'static str> {
    match guid {
        "00000001-0000-0010-8000-00aa00389b71" => Some("PCM"),
        "00000003-0000-0010-8000-00aa00389b71" => Some("IEEE_FLOAT"),
        _ => None,
    }
}

/// Parse a WAVE_FORMATEX / WAVE_FORMAT_EXTENSIBLE byte buffer (little-endian).
pub fn parse_wave_format(bytes: &[u8], source: &str) -> Option<AudioFormatInfo> {
    if bytes.len() < 16 {
        return None;
    }
    let format_tag = u16::from_le_bytes([bytes[0], bytes[1]]);
    let channels = u16::from_le_bytes([bytes[2], bytes[3]]);
    let sample_rate = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let avg_bytes_per_sec = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let block_align = u16::from_le_bytes([bytes[12], bytes[13]]);
    let bits_per_sample = u16::from_le_bytes([bytes[14], bytes[15]]);

    let mut valid_bits_per_sample = None;
    let mut channel_mask = None;
    let mut sub_format = None;
    let mut sub_format_name_value = None;

    if format_tag == 0xFFFE && bytes.len() >= 40 {
        let cb_size = u16::from_le_bytes([bytes[16], bytes[17]]);
        if cb_size >= 22 {
            valid_bits_per_sample = Some(u16::from_le_bytes([bytes[18], bytes[19]]));
            channel_mask = Some(u32::from_le_bytes([
                bytes[20], bytes[21], bytes[22], bytes[23],
            ]));
            let guid_bytes: [u8; 16] = match bytes[24..40].try_into() {
                Ok(g) => g,
                Err(_) => return None,
            };
            let guid: GUID =
                unsafe { std::ptr::read_unaligned(guid_bytes.as_ptr() as *const GUID) };
            let text = guid_hyphenated(&guid);
            sub_format_name_value = sub_format_name(&text).map(|s| s.to_string());
            sub_format = Some(text);
        }
    }

    let summary = format!(
        "{} Hz / {}-bit ({} valid bits) / {} ch",
        sample_rate,
        bits_per_sample,
        valid_bits_per_sample.unwrap_or(bits_per_sample),
        channels
    );

    Some(AudioFormatInfo {
        source: source.to_string(),
        format_tag,
        format_tag_name: format_tag_name(format_tag),
        channels,
        sample_rate,
        bits_per_sample,
        valid_bits_per_sample,
        channel_mask,
        block_align,
        avg_bytes_per_sec,
        sub_format,
        sub_format_name: sub_format_name_value,
        summary,
    })
}

unsafe fn property_string(store: &IPropertyStore, key: *const PROPERTYKEY) -> Option<String> {
    let pv = store.GetValue(key).ok()?;
    let text = pv.to_string();
    let trimmed = text.trim_matches('\0').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

unsafe fn device_format_from_store(store: &IPropertyStore) -> Option<AudioFormatInfo> {
    let pv = store
        .GetValue(&PKEY_AudioEngine_DeviceFormat as *const PROPERTYKEY)
        .ok()?;
    let raw = pv.as_raw();
    let inner = raw.Anonymous.Anonymous;
    if inner.vt != VT_BLOB.0 {
        return None;
    }
    let blob = inner.Anonymous.blob;
    if blob.pBlobData.is_null() || blob.cbSize == 0 {
        return None;
    }
    let bytes = std::slice::from_raw_parts(blob.pBlobData, blob.cbSize as usize);
    parse_wave_format(bytes, "DeviceFormat")
}

unsafe fn mix_format(device: &IMMDevice) -> Option<AudioFormatInfo> {
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
    let fmt = client.GetMixFormat().ok()?;
    if fmt.is_null() {
        return None;
    }
    let tag = (*fmt).wFormatTag;
    let len: usize = if tag == 0xFFFE { 40 } else { 18 };
    let bytes = std::slice::from_raw_parts(fmt as *const u8, len);
    let parsed = parse_wave_format(bytes, "MixFormat");
    CoTaskMemFree(Some(fmt as *const c_void));
    parsed
}

unsafe fn device_id(device: &IMMDevice) -> Option<String> {
    let ptr: PWSTR = device.GetId().ok()?;
    if ptr.is_null() {
        return None;
    }
    let id = match ptr.to_string() {
        Ok(s) => s,
        Err(_) => {
            CoTaskMemFree(Some(ptr.0 as *const c_void));
            return None;
        }
    };
    CoTaskMemFree(Some(ptr.0 as *const c_void));
    Some(id)
}

unsafe fn default_capture_id(enumerator: &IMMDeviceEnumerator, role: ERole) -> Option<String> {
    let device = enumerator.GetDefaultAudioEndpoint(eCapture, role).ok()?;
    device_id(&device)
}

fn has_dji_audio_marker(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    value.contains("vid_2ca3") || value.contains("wireless mic rx") || value.contains("dji")
}

/// Whether Windows exposes an active DJI capture endpoint. Only endpoint metadata is read.
/// Returns `None` if the inventory could not be read and no DJI endpoint was found.
pub fn dji_capture_present() -> Option<bool> {
    // SAFETY: all COM interfaces are local to this thread and are dropped before uninitializing.
    unsafe {
        let did_init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let present = (|| {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let collection = enumerator
                .EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
                .ok()?;
            let mut complete = true;
            for index in 0..collection.GetCount().ok()? {
                let Ok(device) = collection.Item(index) else {
                    complete = false;
                    continue;
                };
                if device_id(&device)
                    .as_deref()
                    .is_some_and(has_dji_audio_marker)
                {
                    return Some(true);
                }
                let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
                    complete = false;
                    continue;
                };
                if [
                    &PKEY_Device_FriendlyName,
                    &PKEY_Device_DeviceDesc,
                    &PKEY_DeviceInterface_FriendlyName,
                ]
                .into_iter()
                .filter_map(|key| property_string(&store, key))
                .any(|name| has_dji_audio_marker(&name))
                {
                    return Some(true);
                }
            }
            complete.then_some(false)
        })();
        if did_init {
            CoUninitialize();
        }
        present
    }
}

/// Enumerate capture endpoints and their formats. Strictly read-only.
pub fn probe_audio() -> Result<AudioProbe, String> {
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let did_init = init.is_ok();

        let result = (|| -> Result<AudioProbe, String> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("CoCreateInstance(MMDeviceEnumerator) failed: {e}"))?;

            let defaults = DefaultCaptureInfo {
                console: default_capture_id(&enumerator, eConsole),
                multimedia: default_capture_id(&enumerator, eMultimedia),
                communications: default_capture_id(&enumerator, eCommunications),
            };

            let collection = enumerator
                .EnumAudioEndpoints(eCapture, DEVICE_STATE(ALL_DEVICE_STATES))
                .map_err(|e| format!("EnumAudioEndpoints failed: {e}"))?;
            let count = collection
                .GetCount()
                .map_err(|e| format!("IMMDeviceCollection::GetCount failed: {e}"))?;

            let mut endpoints = Vec::new();
            for i in 0..count {
                let device = match collection.Item(i) {
                    Ok(d) => d,
                    Err(_) => continue,
                };
                let id = match device_id(&device) {
                    Some(id) => id,
                    None => continue,
                };

                let mut state: u32 = 0;
                let _ = device.GetState(&mut state);

                let store = device.OpenPropertyStore(STGM_READ).ok();
                let (friendly_name, device_desc, interface_name, device_format) = match &store {
                    Some(s) => (
                        property_string(s, &PKEY_Device_FriendlyName as *const PROPERTYKEY),
                        property_string(s, &PKEY_Device_DeviceDesc as *const PROPERTYKEY),
                        property_string(
                            s,
                            &PKEY_DeviceInterface_FriendlyName as *const PROPERTYKEY,
                        ),
                        device_format_from_store(s),
                    ),
                    None => (None, None, None, None),
                };
                let mix = mix_format(&device);

                let haystack = format!(
                    "{} {} {} {}",
                    friendly_name.as_deref().unwrap_or(""),
                    device_desc.as_deref().unwrap_or(""),
                    interface_name.as_deref().unwrap_or(""),
                    id
                );
                let is_dji = has_dji_audio_marker(&haystack);

                let is_default_console = defaults.console.as_deref() == Some(id.as_str());
                let is_default_multimedia = defaults.multimedia.as_deref() == Some(id.as_str());
                let is_default_communications =
                    defaults.communications.as_deref() == Some(id.as_str());

                endpoints.push(AudioEndpointInfo {
                    id,
                    friendly_name,
                    device_desc,
                    interface_name,
                    state,
                    state_name: state_name(state),
                    is_dji,
                    is_default_console,
                    is_default_multimedia,
                    is_default_communications,
                    device_format,
                    mix_format: mix,
                });
            }

            let dji_is_default = |target: &Option<String>| -> bool {
                match target {
                    Some(t) => endpoints.iter().any(|e| e.is_dji && e.id == *t),
                    None => false,
                }
            };

            let dji_endpoint_present = endpoints.iter().any(|e| e.is_dji);
            Ok(AudioProbe {
                dji_is_default_console: dji_is_default(&defaults.console),
                dji_is_default_multimedia: dji_is_default(&defaults.multimedia),
                dji_is_default_communications: dji_is_default(&defaults.communications),
                endpoints,
                defaults,
                dji_endpoint_present,
            })
        })();

        if did_init {
            CoUninitialize();
        }

        result
    }
}

/// Render a human-readable audio section for `smb-diag probe`.
pub fn render_audio(probe: &AudioProbe) -> String {
    let mut out = String::new();
    out.push_str("Windows audio capture endpoints (MMDevice, read-only)\n");
    out.push_str(&format!(
        "  default capture (console):        {}\n",
        probe.defaults.console.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!(
        "  default capture (multimedia):     {}\n",
        probe.defaults.multimedia.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!(
        "  default capture (communications): {}\n",
        probe.defaults.communications.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!(
        "  DJI Wireless Mic Rx endpoint present: {}\n",
        probe.dji_endpoint_present
    ));
    out.push_str(&format!(
        "  DJI Wireless Mic Rx is default capture: console={} multimedia={} communications={}\n",
        probe.dji_is_default_console,
        probe.dji_is_default_multimedia,
        probe.dji_is_default_communications
    ));
    if probe.endpoints.is_empty() {
        out.push_str("  (no capture endpoints)\n");
    }
    for e in &probe.endpoints {
        let detail = e.is_dji;
        let default_tags = {
            let mut tags = Vec::new();
            if e.is_default_console {
                tags.push("console");
            }
            if e.is_default_multimedia {
                tags.push("multimedia");
            }
            if e.is_default_communications {
                tags.push("communications");
            }
            if tags.is_empty() {
                "none".to_string()
            } else {
                tags.join("|")
            }
        };
        let fmt_summary = e
            .device_format
            .as_ref()
            .map(|f| f.summary.clone())
            .unwrap_or_else(|| "(no device format)".to_string());
        if !detail {
            out.push_str(&format!(
                "  -{} [{}] {} | default={} | {}\n",
                if e.is_dji { " [DJI]" } else { "" },
                e.state_name,
                e.friendly_name.as_deref().unwrap_or("(unnamed)"),
                default_tags,
                fmt_summary
            ));
            continue;
        }
        out.push_str(&format!(
            "  -{} {}\n",
            if e.is_dji { " [DJI]" } else { "" },
            e.friendly_name.as_deref().unwrap_or("(unnamed)")
        ));
        out.push_str(&format!("      id: {}\n", e.id));
        if let Some(d) = &e.device_desc {
            out.push_str(&format!("      device desc: {d}\n"));
        }
        if let Some(i) = &e.interface_name {
            out.push_str(&format!("      interface: {i}\n"));
        }
        out.push_str(&format!("      state: {} ({})\n", e.state, e.state_name));
        out.push_str(&format!(
            "      default: console={} multimedia={} communications={}\n",
            e.is_default_console, e.is_default_multimedia, e.is_default_communications
        ));
        if let Some(f) = &e.device_format {
            out.push_str(&format!("      device format: {}\n", f.summary));
            out.push_str(&format!(
                "        tag=0x{:04X}={} mask={:?} subformat={} ({})\n",
                f.format_tag,
                f.format_tag_name,
                f.channel_mask,
                f.sub_format.as_deref().unwrap_or("-"),
                f.sub_format_name.as_deref().unwrap_or("-")
            ));
        }
        if let Some(f) = &e.mix_format {
            out.push_str(&format!("      mix format:    {}\n", f.summary));
            out.push_str(&format!(
                "        tag=0x{:04X}={} mask={:?} subformat={} ({})\n",
                f.format_tag,
                f.format_tag_name,
                f.channel_mask,
                f.sub_format.as_deref().unwrap_or("-"),
                f.sub_format_name.as_deref().unwrap_or("-")
            ));
        }
    }
    out
}

/// Avoid an unused-import warning if `PWSTR` is only used conditionally.
#[allow(dead_code)]
fn _pwstr_type_anchor(p: *const PWSTR) -> bool {
    p.is_null()
}
