//! Serial-number redaction for anonymous diagnostic reports.
//!
//! `export-report` is meant to be attached to public GitHub issues, so the
//! JSON output must never contain raw serial numbers or machine-specific
//! device instance hashes. All string values pass through [`redact_text`]:
//!
//! * GUID contents inside `{...}` become `{<guid>}`.
//! * PnP/interface instance hashes such as `8&197f3bb7&0&0000` become
//!   `<instance>`.
//! * Long alphanumeric tokens that contain at least one digit (12/14 digit
//!   serial numbers, USB serial strings such as `0123456789AB`, ...) become
//!   `<masked:len=N>`.
//!
//! Friendly names (`Wireless Mic Rx`), USB ids (`VID_2CA3`, `PID_4015`) and
//! class names are left untouched so the report stays useful.

/// Mask a single serial-like value.
///
/// Empty/whitespace input yields an empty string. Serial-like tokens are
/// replaced with `<masked:len=N>`; anything else is passed through
/// [`redact_text`].
#[allow(dead_code)]
pub fn mask_serial(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_serial_like(trimmed) {
        format!("<masked:len={}>", trimmed.chars().count())
    } else {
        redact_text(trimmed)
    }
}

/// Whether a value looks like a serial number: 8+ ASCII alphanumerics with at
/// least one digit and no separators.
#[allow(dead_code)]
pub fn is_serial_like(value: &str) -> bool {
    let len = value.chars().count();
    len >= 8
        && value.chars().all(|c| c.is_ascii_alphanumeric())
        && value.chars().any(|c| c.is_ascii_digit())
}

/// Redact serial-like tokens from an arbitrary diagnostic string.
pub fn redact_text(text: &str) -> String {
    let without_guids = redact_guids(text);
    let without_instances = redact_instance_hashes(&without_guids);
    redact_long_tokens(&without_instances)
}

/// Replace GUID contents (`{758ac738-d553-...}`) with `{<guid>}`.
fn redact_guids(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        match after_open.find('}') {
            Some(close) => {
                let inner = &after_open[..close];
                if inner.contains('-') && inner.len() >= 32 && !inner.contains(char::is_whitespace)
                {
                    out.push_str("{<guid>}");
                } else {
                    out.push('{');
                    out.push_str(inner);
                    out.push('}');
                }
                rest = &after_open[close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Replace PnP instance hashes such as `8&197f3bb7&0&0000` with `<instance>`.
///
/// A token qualifies when it is a maximal run of hex digits and `&`, is at
/// least 9 characters long and contains at least one `&`. `VID_2CA3&PID_4015`
/// is not touched because the run stops at `V`, `I`, `P` and `_`.
fn redact_instance_hashes(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let is_hash_char = b.is_ascii_hexdigit() || b == b'&';
        if is_hash_char {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'&') {
                i += 1;
            }
            let token = &text[start..i];
            if token.len() >= 9 && token.contains('&') {
                out.push_str("<instance>");
            } else {
                out.push_str(token);
            }
        } else {
            // Copy one full UTF-8 character to stay on character boundaries.
            let ch = text[i..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Replace long alphanumeric tokens (10+ chars, at least one digit) with
/// `<masked:len=N>`.
fn redact_long_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let token = &text[start..i];
            let has_digit = token.bytes().any(|c| c.is_ascii_digit());
            if token.len() >= 10 && has_digit {
                out.push_str(&format!("<masked:len={}>", token.len()));
            } else {
                out.push_str(token);
            }
        } else {
            let ch = text[i..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Recursively redact every string value inside a JSON value.
pub fn redact_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) => {
            *s = redact_text(s);
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json(item);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                redact_json(item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_14_digit_serial() {
        let out = redact_text("serial 12345678901234 was found");
        assert!(out.contains("<masked:len=14>"), "got: {out}");
        assert!(!out.contains("12345678901234"));
    }

    #[test]
    fn masks_usb_instance_serial_but_keeps_vid_pid() {
        let out = redact_text(r"USB\VID_2CA3&PID_4015\0123456789AB");
        assert!(out.contains("VID_2CA3&PID_4015"), "got: {out}");
        assert!(out.contains("<masked:len=12>"), "got: {out}");
        assert!(!out.contains("0123456789AB"));
    }

    #[test]
    fn masks_hid_interface_instance_hash() {
        let path = r"\\?\hid#vid_2ca3&pid_4015&mi_00#8&197f3bb7&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let out = redact_text(path);
        assert!(out.contains("vid_2ca3&pid_4015&mi_00"), "got: {out}");
        assert!(out.contains("<instance>"), "got: {out}");
        assert!(out.contains("{<guid>}"), "got: {out}");
        assert!(!out.contains("197f3bb7"), "got: {out}");
        assert!(!out.contains("4d1e55b2"), "got: {out}");
    }

    #[test]
    fn keeps_non_serial_text() {
        assert_eq!(redact_text("Wireless Mic Rx"), "Wireless Mic Rx");
        assert_eq!(redact_text("2CA3:4015"), "2CA3:4015");
        assert_eq!(redact_text("VID_2CA3"), "VID_2CA3");
        assert_eq!(redact_text("com.dji.mic"), "com.dji.mic");
        assert_eq!(redact_text("{0.0.1.00000000}"), "{0.0.1.00000000}");
        assert_eq!(redact_text("DJI Mic Mini 2S"), "DJI Mic Mini 2S");
    }

    #[test]
    fn mask_serial_handles_values() {
        assert_eq!(mask_serial("0123456789AB"), "<masked:len=12>");
        assert_eq!(mask_serial("  "), "");
        assert_eq!(mask_serial("Wireless Mic Rx"), "Wireless Mic Rx");
    }

    #[test]
    fn serial_like_detection() {
        assert!(is_serial_like("0123456789AB"));
        assert!(is_serial_like("12345678901234"));
        assert!(!is_serial_like("Wireless"));
        assert!(!is_serial_like("DJI Mic"));
        assert!(!is_serial_like("short1"));
    }

    #[test]
    fn redacts_json_recursively() {
        let mut value = serde_json::json!({
            "path": r"\\?\hid#vid_2ca3&pid_4015&mi_00&col03#8&197f3bb7&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
            "serial": "0123456789AB",
            "nested": [{"note": "14 digits: 12345678901234", "name": "Wireless Mic Rx"}],
            "count": 3
        });
        redact_json(&mut value);
        let text = value.to_string();
        assert!(!text.contains("0123456789AB"), "got: {text}");
        assert!(!text.contains("12345678901234"), "got: {text}");
        assert!(!text.contains("197f3bb7"), "got: {text}");
        assert!(text.contains("Wireless Mic Rx"), "got: {text}");
        assert!(text.contains("vid_2ca3&pid_4015&mi_00"), "got: {text}");
        assert_eq!(value["count"], 3);
    }
}
