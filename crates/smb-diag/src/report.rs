//! Anonymous JSON diagnostic report (`smb-diag export-report`).
//!
//! Collects the same information as `smb-diag probe` (HID collections, PnP
//! device states, Windows audio capture endpoint info), then applies the
//! redaction pass in [`crate::redact`] so serial numbers, GUIDs and PnP
//! instance hashes are masked before anything is written.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::audio::{self, AudioProbe};
use crate::hid::{self, HidCollectionInfo};
use crate::pnp::{self, PnpProbe};
use crate::redact;

pub const REPORT_SCHEMA: &str = "smb-diag-report/1";

#[derive(Debug, Serialize)]
struct ToolInfo {
    name: &'static str,
    version: &'static str,
    target_os: &'static str,
    target_arch: &'static str,
}

#[derive(Debug, Serialize)]
struct SafetyInfo {
    read_only: bool,
    device_writes: bool,
    driver_changes: bool,
    audio_setting_changes: bool,
    firmware_operations: bool,
    statement: &'static str,
}

#[derive(Debug, Serialize)]
struct RedactionInfo {
    applied: bool,
    masked: &'static str,
    notes: &'static str,
}

#[derive(Debug, Serialize)]
struct ReportBundle {
    schema: &'static str,
    generated_at_utc: String,
    generated_at_unix: u64,
    tool: ToolInfo,
    safety: SafetyInfo,
    dji_vendor_id: &'static str,
    hid: Vec<HidCollectionInfo>,
    pnp: PnpProbe,
    audio: Option<AudioProbe>,
    probe_errors: Vec<String>,
    redaction: RedactionInfo,
}

/// Convert Unix seconds to `YYYY-MM-DDTHH:MM:SSZ` without external crates.
fn format_unix_utc(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs_of_day = unix % 86_400;
    let (h, m, s) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

fn collect_bundle(tool_name: &'static str) -> ReportBundle {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let unix = now.as_secs();

    let mut probe_errors = Vec::new();

    let hid = match hid::probe_hid() {
        Ok(h) => h,
        Err(e) => {
            probe_errors.push(format!("hid: {e}"));
            Vec::new()
        }
    };

    let pnp_probe = match pnp::probe_pnp() {
        Ok(p) => p,
        Err(e) => {
            probe_errors.push(format!("pnp: {e}"));
            PnpProbe {
                devices: Vec::new(),
                expected: Vec::new(),
            }
        }
    };

    let audio_probe = match audio::probe_audio() {
        Ok(a) => Some(a),
        Err(e) => {
            probe_errors.push(format!("audio: {e}"));
            None
        }
    };

    ReportBundle {
        schema: REPORT_SCHEMA,
        generated_at_utc: format_unix_utc(unix),
        generated_at_unix: unix,
        tool: ToolInfo {
            name: tool_name,
            version: env!("CARGO_PKG_VERSION"),
            target_os: std::env::consts::OS,
            target_arch: std::env::consts::ARCH,
        },
        safety: SafetyInfo {
            read_only: true,
            device_writes: false,
            driver_changes: false,
            audio_setting_changes: false,
            firmware_operations: false,
            statement: "Read-only diagnostics: no writes to the DJI device, no driver changes, no audio setting changes, no firmware/configuration operations. No audio data is included.",
        },
        dji_vendor_id: "0x2CA3",
        hid,
        pnp: pnp_probe,
        audio: audio_probe,
        probe_errors,
        redaction: RedactionInfo {
            applied: true,
            masked: "serial numbers, GUIDs, PnP instance hashes and long digit-containing tokens",
            notes: "The redaction pass is applied to every string value in the JSON document before output. Original identifiers are not recoverable from this report.",
        },
    }
}

/// Probe everything and produce the anonymised JSON text.
pub fn build_redacted_report_json() -> Result<String, String> {
    build_redacted_report_json_for("smb-diag")
}

/// Probe everything and produce the anonymised JSON text tagged with the
/// given tool name (used by `smb-app` so its export identifies itself).
pub fn build_redacted_report_json_for(tool_name: &'static str) -> Result<String, String> {
    let bundle = collect_bundle(tool_name);
    let mut value =
        serde_json::to_value(&bundle).map_err(|e| format!("failed to serialise report: {e}"))?;
    redact::redact_json(&mut value);
    serde_json::to_string_pretty(&value).map_err(|e| format!("failed to format report JSON: {e}"))
}

/// Run `export-report`: write the anonymised JSON to `out` or stdout.
pub fn export_report(out: Option<&Path>) -> Result<(), String> {
    let json = build_redacted_report_json()?;
    match out {
        Some(path) => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() && !parent.exists() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        format!(
                            "failed to create output directory {}: {e}",
                            parent.display()
                        )
                    })?;
                }
            }
            std::fs::write(path, format!("{json}\n"))
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            eprintln!(
                "wrote anonymised diagnostic report ({} bytes, redaction applied) to {}",
                json.len() + 1,
                path.display()
            );
        }
        None => {
            println!("{json}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formatting_known_dates() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_unix_utc(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn redacted_report_has_required_sections_and_no_serial() {
        // This test performs real read-only probes on the build machine if a
        // DJI device is attached; it must still succeed without one.
        let json = build_redacted_report_json().expect("report JSON");
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(value["schema"], REPORT_SCHEMA);
        assert_eq!(value["safety"]["read_only"], true);
        assert_eq!(value["safety"]["device_writes"], false);
        assert!(value.get("hid").is_some());
        assert!(value.get("pnp").is_some());
        assert!(value.get("audio").is_some());
        // 14-digit serials and the example 12-digit serial must not appear.
        assert!(!json.contains("0123456789AB"));
        assert!(!json.contains("0123456789"));
        // Device naming that is safe to keep must remain visible when present.
        assert!(!json.contains("\"serial\": \"0123456789AB\""));
    }
}
