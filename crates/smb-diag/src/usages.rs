//! HID usage name lookup for the diagnostic output.
//!
//! Names follow the USB HID Usage Tables (and the Windows SDK `hidusage.h`)
//! for the usages that DJI receivers are known to expose: Consumer (0x0C),
//! Telephony (0x0B) and Button (0x09).

/// Return a short name for a HID usage, or `None` when unknown.
pub fn usage_name(page: u16, usage: u16) -> Option<&'static str> {
    match (page, usage) {
        // --- Consumer page (0x0C) -------------------------------------
        (0x0C, 0xB0) => Some("Play"),
        (0x0C, 0xB1) => Some("Pause"),
        (0x0C, 0xB2) => Some("Record"),
        (0x0C, 0xB3) => Some("Fast Forward"),
        (0x0C, 0xB4) => Some("Rewind"),
        (0x0C, 0xB5) => Some("Scan Next Track"),
        (0x0C, 0xB6) => Some("Scan Previous Track"),
        (0x0C, 0xB7) => Some("Stop"),
        (0x0C, 0xCD) => Some("Play/Pause"),
        (0x0C, 0xCF) => Some("Voice Command"),
        (0x0C, 0xE2) => Some("Mute"),
        (0x0C, 0xE9) => Some("Volume Increment"),
        (0x0C, 0xEA) => Some("Volume Decrement"),

        // --- Telephony Device page (0x0B) -----------------------------
        (0x0B, 0x20) => Some("Hook Switch"),
        (0x0B, 0x21) => Some("Flash"),
        (0x0B, 0x22) => Some("Feature"),
        (0x0B, 0x23) => Some("Hold"),
        (0x0B, 0x24) => Some("Redial"),
        (0x0B, 0x25) => Some("Transfer"),
        (0x0B, 0x26) => Some("Drop"),
        (0x0B, 0x27) => Some("Park"),
        (0x0B, 0x28) => Some("Forward Calls"),
        (0x0B, 0x29) => Some("Alternate Function"),
        (0x0B, 0x2A) => Some("Line"),
        (0x0B, 0x2B) => Some("Speaker Phone"),
        (0x0B, 0x2C) => Some("Conference"),
        (0x0B, 0x2D) => Some("Ring Enable"),
        (0x0B, 0x2E) => Some("Ring Select"),
        (0x0B, 0x2F) => Some("Phone Mute"),
        (0x0B, 0x30) => Some("Caller ID"),
        (0x0B, 0x31) => Some("Send"),
        (0x0B, 0x50) => Some("Speed Dial"),
        (0x0B, 0x51) => Some("Store Number"),
        (0x0B, 0x52) => Some("Recall Number"),
        (0x0B, 0x53) => Some("Phone Directory"),
        (0x0B, 0x70) => Some("Voice Mail"),
        (0x0B, 0x71) => Some("Screen Calls"),
        (0x0B, 0x72) => Some("Do Not Disturb"),
        (0x0B, 0x73) => Some("Message"),
        (0x0B, 0x74) => Some("Answer On/Off"),
        (0x0B, 0x97) => Some("Line Busy Tone"),
        (0x0B, 0xB0) => Some("Phone Key 0"),
        (0x0B, 0xB1) => Some("Phone Key 1"),
        (0x0B, 0xB2) => Some("Phone Key 2"),
        (0x0B, 0xB3) => Some("Phone Key 3"),
        (0x0B, 0xB4) => Some("Phone Key 4"),
        (0x0B, 0xB5) => Some("Phone Key 5"),
        (0x0B, 0xB6) => Some("Phone Key 6"),
        (0x0B, 0xB7) => Some("Phone Key 7"),
        (0x0B, 0xB8) => Some("Phone Key 8"),
        (0x0B, 0xB9) => Some("Phone Key 9"),
        (0x0B, 0xBA) => Some("Phone Key Star"),
        (0x0B, 0xBB) => Some("Phone Key Pound"),
        (0x0B, 0xBC) => Some("Phone Key A"),
        (0x0B, 0xBD) => Some("Phone Key B"),
        (0x0B, 0xBE) => Some("Phone Key C"),
        (0x0B, 0xBF) => Some("Phone Key D"),
        (0x0B, 0xC0) => Some("Phone Call History Key"),
        (0x0B, 0xC1) => Some("Phone Caller ID Key"),
        (0x0B, 0xC2) => Some("Phone Settings Key"),

        // --- Button page (0x09) ---------------------------------------
        (0x09, 0x01) => Some("Button 1"),
        (0x09, 0x02) => Some("Button 2"),
        (0x09, 0x03) => Some("Button 3"),
        (0x09, 0x04) => Some("Button 4"),
        (0x09, 0x05) => Some("Button 5"),
        (0x09, 0x06) => Some("Button 6"),
        (0x09, 0x07) => Some("Button 7"),
        (0x09, 0x08) => Some("Button 8"),

        _ => None,
    }
}

/// Name of a HID usage page (the ones relevant to the DJI receiver).
pub fn page_name(page: u16) -> &'static str {
    match page {
        0x09 => "Button",
        0x0B => "Telephony",
        0x0C => "Consumer",
        0xFF82 => "Vendor 0xFF82",
        0xFF90 => "Vendor 0xFF90",
        _ => "Unknown",
    }
}

/// Format a usage as `Page:Name (0xPPPP:0xUUUU)`.
pub fn format_usage(page: u16, usage: u16) -> String {
    match usage_name(page, usage) {
        Some(name) => format!(
            "{}:{} (0x{:04X}:0x{:04X})",
            page_name(page),
            name,
            page,
            usage
        ),
        None => format!(
            "{}:Unknown (0x{:04X}:0x{:04X})",
            page_name(page),
            page,
            usage
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_consumer_usages() {
        assert_eq!(usage_name(0x0C, 0xE2), Some("Mute"));
        assert_eq!(usage_name(0x0C, 0xCD), Some("Play/Pause"));
        assert_eq!(usage_name(0x0C, 0xB7), Some("Stop"));
    }

    #[test]
    fn known_telephony_usages() {
        assert_eq!(usage_name(0x0B, 0x20), Some("Hook Switch"));
        assert_eq!(usage_name(0x0B, 0x2F), Some("Phone Mute"));
        assert_eq!(usage_name(0x0B, 0xB0), Some("Phone Key 0"));
        assert_eq!(usage_name(0x0B, 0xBB), Some("Phone Key Pound"));
    }

    #[test]
    fn button_page_usages() {
        assert_eq!(usage_name(0x09, 0x07), Some("Button 7"));
    }

    #[test]
    fn unknown_usage_is_none_and_formats_as_hex() {
        assert_eq!(usage_name(0x0C, 0x1234), None);
        assert_eq!(
            format_usage(0x0C, 0x1234),
            "Consumer:Unknown (0x000C:0x1234)"
        );
        assert_eq!(page_name(0xFF90), "Vendor 0xFF90");
        assert_eq!(page_name(0xFF82), "Vendor 0xFF82");
    }

    #[test]
    fn formats_known_usage() {
        assert_eq!(
            format_usage(0x0C, 0xE9),
            "Consumer:Volume Increment (0x000C:0x00E9)"
        );
    }
}
