//! Shared read-only types for the Skydive + Dot Mic Bridge.
//!
//! Phase A defines device identifiers and the safety contract. The bridge
//! domain layer adds the type-level read-only allowlist ([`safety`]),
//! fail-closed transmitter attribution ([`identity`]), per-TX mode gating
//! ([`mode`]), capability tracking ([`capabilities`]), normalized button
//! events ([`event`]), gesture recognition ([`gesture`]), the extensible
//! action target plus listening guard ([`target`]), PC-side configuration
//! ([`config`]), read-only transmitter telemetry ([`telemetry`]) and the
//! unified user-facing status ([`status`]).
//!
//! This crate is OS-independent and intentionally contains no code that writes
//! to a DJI device, changes Windows drivers/audio settings, or performs
//! firmware/configuration operations.

#![warn(missing_docs)]

use std::fmt;

pub mod capabilities;
pub mod config;
pub mod event;
pub mod gesture;
pub mod i18n;
pub mod identity;
pub mod mode;
pub mod safety;
pub mod status;
pub mod target;
pub mod telemetry;
pub mod volume_suppression;

/// DJI USB vendor id.
pub const DJI_VENDOR_ID: u16 = 0x2CA3;

/// Receiver families that can be recognised from their USB vendor/product ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RxKind {
    /// DJI Mic 3 / DJI Mic Mini 2S receiver (`2CA3:4015`, vendor control interface 4).
    StandardRx4015,
    /// The same receiver family re-enumerated in 4-channel mode (`2CA3:4115`).
    StandardRx4115,
    /// DJI Mic Mini / DJI Mic Series Mobile Receiver (`2CA3:4011`, interface 6).
    MobileRx4011,
    /// Any other device (including non-DJI hardware).
    Unknown,
}

impl RxKind {
    /// Classify a USB device from its vendor and product ids.
    pub const fn from_usb_ids(vendor_id: u16, product_id: u16) -> Self {
        if vendor_id != DJI_VENDOR_ID {
            return Self::Unknown;
        }
        match product_id {
            0x4015 => Self::StandardRx4015,
            0x4115 => Self::StandardRx4115,
            0x4011 => Self::MobileRx4011,
            _ => Self::Unknown,
        }
    }

    /// USB product id for this receiver kind, if known.
    pub const fn product_id(self) -> Option<u16> {
        match self {
            Self::StandardRx4015 => Some(0x4015),
            Self::StandardRx4115 => Some(0x4115),
            Self::MobileRx4011 => Some(0x4011),
            Self::Unknown => None,
        }
    }

    /// Short human readable label used in diagnostics output.
    pub const fn label(self) -> &'static str {
        match self {
            Self::StandardRx4015 => "DJI standard RX (2CA3:4015)",
            Self::StandardRx4115 => "DJI standard RX, 4ch mode (2CA3:4115)",
            Self::MobileRx4011 => "DJI mobile RX / DJI Mic Mini (2CA3:4011)",
            Self::Unknown => "unknown device",
        }
    }

    /// Whether this is a DJI receiver kind that the bridge supports.
    pub const fn is_supported_receiver(self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

impl fmt::Display for RxKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A device identity derived from USB or PnP identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId {
    /// USB vendor id.
    pub vendor_id: u16,
    /// USB product id.
    pub product_id: u16,
    /// Receiver family derived from the ids.
    pub kind: RxKind,
}

impl DeviceId {
    /// Build a `DeviceId` from USB vendor/product ids.
    pub const fn new(vendor_id: u16, product_id: u16) -> Self {
        Self {
            vendor_id,
            product_id,
            kind: RxKind::from_usb_ids(vendor_id, product_id),
        }
    }

    /// Whether the vendor id belongs to DJI.
    pub const fn is_dji(&self) -> bool {
        self.vendor_id == DJI_VENDOR_ID
    }

    /// The two IDs whose HID button operation was checked with Mic Mini 2S hardware.
    pub const fn hid_button_verified_on_hardware(&self) -> bool {
        matches!(self.kind, RxKind::StandardRx4015 | RxKind::MobileRx4011)
    }

    /// Receiver family of this device.
    pub const fn kind(&self) -> RxKind {
        self.kind
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04X}:{:04X} ({})",
            self.vendor_id, self.product_id, self.kind
        )
    }
}

/// Parse `VID_xxxx` / `PID_xxxx` pairs out of a PnP instance id or device
/// interface path, for example `USB\VID_2CA3&PID_4015\0123456789AB` or
/// `\\?\hid#vid_2ca3&pid_4015&mi_00&col01#...`.
pub fn parse_device_id(text: &str) -> Option<DeviceId> {
    let upper = text.to_ascii_uppercase();
    let parse = |prefix| {
        let hex = upper
            .split(['#', '\\', '&', ':'])
            .find_map(|token| token.strip_prefix(prefix))?;
        if hex.len() != 4 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(hex, 16).ok()
    };
    let vid = parse("VID_")?;
    let pid = parse("PID_")?;
    Some(DeviceId::new(vid, pid))
}

/// Read-only safety contract for the Skydive + Dot Mic Bridge.
///
/// All Phase A diagnostics are strictly read-only: the binary must never write
/// to the DJI device, change Windows drivers, change Windows audio settings or
/// perform firmware/configuration operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafetyContract;

impl SafetyContract {
    /// Every operation in this workspace is read-only.
    pub const READ_ONLY: bool = true;
    /// No USB/HID writes (no output/feature reports, no vendor bulk writes).
    pub const ALLOWS_DEVICE_WRITES: bool = false;
    /// No Windows driver replacement or installation.
    pub const ALLOWS_DRIVER_CHANGES: bool = false;
    /// No Windows audio setting or default-device changes.
    pub const ALLOWS_AUDIO_SETTING_CHANGES: bool = false;
    /// No DJI firmware or configuration operations.
    pub const ALLOWS_FIRMWARE_OPERATIONS: bool = false;
    /// Single-line summary of the contract.
    pub const STATEMENT: &'static str = "Read-only diagnostics: no writes to the DJI device, \
no driver changes, no audio setting changes, no firmware/configuration operations.";
    /// Name of the DJI vendor id that is recognised by this workspace.
    pub const RECOGNISED_VENDOR_ID: u16 = DJI_VENDOR_ID;

    /// Compile-time check that every read-only guarantee still holds.
    pub const fn is_read_only() -> bool {
        Self::READ_ONLY
            && !Self::ALLOWS_DEVICE_WRITES
            && !Self::ALLOWS_DRIVER_CHANGES
            && !Self::ALLOWS_AUDIO_SETTING_CHANGES
            && !Self::ALLOWS_FIRMWARE_OPERATIONS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rx_kind_classifies_known_dji_receivers() {
        assert_eq!(RxKind::from_usb_ids(0x2CA3, 0x4015), RxKind::StandardRx4015);
        assert_eq!(RxKind::from_usb_ids(0x2CA3, 0x4115), RxKind::StandardRx4115);
        assert_eq!(RxKind::from_usb_ids(0x2CA3, 0x4011), RxKind::MobileRx4011);
        assert_eq!(RxKind::from_usb_ids(0x2CA3, 0x9999), RxKind::Unknown);
        assert_eq!(RxKind::from_usb_ids(0x1234, 0x4015), RxKind::Unknown);
    }

    #[test]
    fn rx_kind_product_ids() {
        assert_eq!(RxKind::StandardRx4015.product_id(), Some(0x4015));
        assert_eq!(RxKind::StandardRx4115.product_id(), Some(0x4115));
        assert_eq!(RxKind::MobileRx4011.product_id(), Some(0x4011));
        assert_eq!(RxKind::Unknown.product_id(), None);
        assert!(RxKind::StandardRx4015.is_supported_receiver());
        assert!(!RxKind::Unknown.is_supported_receiver());
    }

    #[test]
    fn device_id_from_usb_ids() {
        let id = DeviceId::new(0x2CA3, 0x4015);
        assert!(id.is_dji());
        assert_eq!(id.kind(), RxKind::StandardRx4015);
        assert_eq!(id.to_string(), "2CA3:4015 (DJI standard RX (2CA3:4015))");

        let other = DeviceId::new(0x0B0E, 0x24C8);
        assert!(!other.is_dji());
        assert_eq!(other.kind(), RxKind::Unknown);
    }

    #[test]
    fn parses_pnp_instance_id() {
        let id = parse_device_id(r"USB\VID_2CA3&PID_4015\0123456789AB").unwrap();
        assert_eq!(id, DeviceId::new(0x2CA3, 0x4015));
        assert_eq!(id.kind(), RxKind::StandardRx4015);
    }

    #[test]
    fn parses_hid_interface_path() {
        let path = r"\\?\hid#vid_2ca3&pid_4015&mi_00&col03#7&1a2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let id = parse_device_id(path).unwrap();
        assert_eq!(id, DeviceId::new(0x2CA3, 0x4015));
        assert_eq!(id.kind(), RxKind::StandardRx4015);
    }

    #[test]
    fn rejects_text_without_vid_pid() {
        assert!(parse_device_id("Wireless Mic Rx").is_none());
        assert!(parse_device_id("USB\\VID_2CA3").is_none());
        assert!(parse_device_id(r"\\?\hid#vid_2ca30&pid_4015#other").is_none());
        assert!(parse_device_id(r"\\?\hid#notvid_2ca3&pid_4015#other").is_none());
    }

    #[test]
    fn safety_contract_is_read_only() {
        assert!(SafetyContract::is_read_only());
        const {
            assert!(SafetyContract::READ_ONLY);
            assert!(!SafetyContract::ALLOWS_DEVICE_WRITES);
            assert!(!SafetyContract::ALLOWS_DRIVER_CHANGES);
            assert!(!SafetyContract::ALLOWS_AUDIO_SETTING_CHANGES);
            assert!(!SafetyContract::ALLOWS_FIRMWARE_OPERATIONS);
        }
        assert_eq!(SafetyContract::RECOGNISED_VENDOR_ID, 0x2CA3);
        assert!(SafetyContract::STATEMENT.contains("Read-only"));
    }
}
