//! Windows passive WinUSB Bulk monitoring layer for DJI receivers.
//!
//! This module opens only the receiver's data interface (`MI_04` for the
//! standard RX, `MI_06` for the mobile RX) through WinUSB and reads Bulk IN
//! transfers. It never enumerates, opens, or writes to the audio (`MI_01`),
//! HID (`MI_00`), or any other function, and it never installs, replaces, or
//! restarts a driver: when the interface is not bound to WinUSB it only
//! reports a structured [`BulkAccessStatus::DriverNotBound`] with guidance.
//!
//! Transmission is strictly limited to [`AllowlistedCommandFrame`] values via
//! [`WinUsbBulkReader::send_allowlisted`]; no other byte sequence can reach
//! the device. The default monitoring path ([`WinUsbBulkReader::read_bulk`]
//! and [`WinUsbBulkReader::pump_passive`]) reads only and transmits nothing.
//!
//! Only the `windows` crate is used (WinUSB, SetupAPI/Configuration Manager,
//! and FileSystem APIs); no external DLL is loaded.

use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::time::{Duration, Instant};

use smb_core::identity::TxSlot;
use smb_core::mode::AudioRoutingStatus;
use smb_core::safety::AllowlistedCommandFrame;
use smb_core::DJI_VENDOR_ID;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Usb::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::adapter::{AdapterEvent, ReceiverProtocolDecoder};
use crate::duml::{
    classify_receiver_model, decode_incoming, DecodedMessage, DumlFrame, FirmwareVersion,
    FrameParser, ReceiverModel, UndocumentedChange, UnknownFrameRecord, UnknownFrameTracker,
};

/// Number of the audio interface (`MI_01`) of the DJI receiver composite device.
pub const AUDIO_INTERFACE_NUMBER: u8 = 1;

/// Default timeout in milliseconds for one synchronous Bulk IN read.
pub const DEFAULT_READ_TIMEOUT_MS: u32 = 200;

/// Size in bytes of the reusable Bulk IN transfer buffer.
pub const BULK_READ_BUFFER_SIZE: usize = 16 * 1024;

/// `HRESULT_FROM_WIN32(ERROR_SEM_TIMEOUT)`, returned when a synchronous
/// `WinUsb_ReadPipe` hits the configured `PIPE_TRANSFER_TIMEOUT`.
const HRESULT_SEM_TIMEOUT: i32 = 0x8007_0000u32 as i32 | ERROR_SEM_TIMEOUT.0 as i32;

// ---------------------------------------------------------------------------
// Target selection (pure logic)
// ---------------------------------------------------------------------------

/// Supported DJI receiver USB targets for passive Bulk monitoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BulkTarget {
    /// Standard RX: VID `0x2CA3`, PID `0x4015` / `0x4115`, interface `MI_04`,
    /// alternate setting 1.
    StandardRx,
    /// Mobile RX: VID `0x2CA3`, PID `0x4011`, interface `MI_06`, alternate
    /// setting 0.
    MobileRx,
}

impl BulkTarget {
    /// All supported targets in detection priority order.
    pub const ALL: [BulkTarget; 2] = [BulkTarget::StandardRx, BulkTarget::MobileRx];

    /// Match USB vendor/product IDs to a supported receiver target.
    pub const fn from_usb_ids(vendor_id: u16, product_id: u16) -> Option<Self> {
        if vendor_id != DJI_VENDOR_ID {
            return None;
        }
        match product_id {
            0x4015 | 0x4115 => Some(Self::StandardRx),
            0x4011 => Some(Self::MobileRx),
            _ => None,
        }
    }

    /// USB interface number (`bInterfaceNumber`) that carries the data endpoint.
    pub const fn interface_number(self) -> u8 {
        match self {
            Self::StandardRx => 4,
            Self::MobileRx => 6,
        }
    }

    /// Alternate setting that exposes the Bulk endpoints.
    pub const fn alternate_setting(self) -> u8 {
        match self {
            Self::StandardRx => 1,
            Self::MobileRx => 0,
        }
    }

    /// Product IDs covered by this target.
    pub const fn product_ids(self) -> &'static [u16] {
        match self {
            Self::StandardRx => &[0x4015, 0x4115],
            Self::MobileRx => &[0x4011],
        }
    }

    /// Human-readable label used in diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::StandardRx => "Standard RX (VID_2CA3, PID_4015/4115, MI_04, alt 1)",
            Self::MobileRx => "Mobile RX (VID_2CA3, PID_4011, MI_06, alt 0)",
        }
    }

    /// Whether `id` identifies this target's data interface.
    pub fn matches(self, id: &UsbInterfaceId) -> bool {
        Self::from_usb_ids(id.vendor_id, id.product_id) == Some(self)
            && id.mi == Some(self.interface_number())
    }
}

/// USB composite-device identity parsed from a PnP instance ID or a device
/// interface path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UsbInterfaceId {
    /// USB vendor ID.
    pub vendor_id: u16,
    /// USB product ID.
    pub product_id: u16,
    /// Interface number (`&MI_xx`), absent for non-composite single-interface devices.
    pub mi: Option<u8>,
    /// Device instance portion (for example `5&2f1c...`), without the interface class GUID.
    pub instance: String,
}

/// Parse a USB PnP instance ID (`USB\VID_2CA3&PID_4015&MI_04\...`) or a USB
/// device interface path (`\\?\usb#vid_2ca3&pid_4015&mi_04#...#{guid}`).
///
/// Returns `None` when `text` is not a USB VID/PID path.
pub fn parse_usb_interface_id(text: &str) -> Option<UsbInterfaceId> {
    let normalized = text.replace('#', "\\");
    let trimmed = normalized
        .strip_prefix("\\\\?\\")
        .or_else(|| normalized.strip_prefix("\\??\\"))
        .unwrap_or(normalized.as_str());
    let upper = trimmed.to_ascii_uppercase();
    if !upper.starts_with("USB\\VID_") {
        return None;
    }
    let mut parts = trimmed.split('\\');
    let _bus = parts.next()?;
    let token_part = parts.next()?;
    let instance_raw = parts.collect::<Vec<_>>().join("\\");
    let instance = instance_raw
        .split('{')
        .next()
        .unwrap_or("")
        .trim_end_matches('\\')
        .to_string();

    let mut vendor_id = None;
    let mut product_id = None;
    let mut mi = None;
    for token in token_part.split('&') {
        let token = token.to_ascii_uppercase();
        if let Some(hex) = token.strip_prefix("VID_") {
            if hex.len() != 4 {
                return None;
            }
            vendor_id = Some(u16::from_str_radix(hex, 16).ok()?);
        } else if let Some(hex) = token.strip_prefix("PID_") {
            if hex.len() != 4 {
                return None;
            }
            product_id = Some(u16::from_str_radix(hex, 16).ok()?);
        } else if let Some(hex) = token.strip_prefix("MI_") {
            if hex.len() != 2 {
                return None;
            }
            mi = Some(u8::from_str_radix(hex, 16).ok()?);
        }
    }

    Some(UsbInterfaceId {
        vendor_id: vendor_id?,
        product_id: product_id?,
        mi,
        instance,
    })
}

/// One USB device interface discovered through `GUID_DEVINTERFACE_USB_DEVICE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbDeviceInterface {
    /// Parsed USB identity of the interface path.
    pub id: UsbInterfaceId,
    /// Device interface path usable with `CreateFileW`.
    pub device_path: String,
}

/// Minimal read-only PnP node information used to detect WinUSB binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PnpNode {
    /// Parsed USB identity of the node instance ID.
    pub id: UsbInterfaceId,
    /// Full device instance ID (`USB\VID_...&MI_...\...`).
    pub instance_id: String,
    /// Service currently bound to the node (`SPDRP_SERVICE`), if any.
    pub service: Option<String>,
    /// Present PnP problem code, or `None` when the node has no problem.
    pub problem_code: Option<u32>,
}

/// A target Bulk interface that is ready for passive WinUSB access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkInterface {
    /// Receiver family this interface belongs to.
    pub target: BulkTarget,
    /// Parsed USB identity.
    pub id: UsbInterfaceId,
    /// PnP device instance ID of the child interface.
    pub device_instance_id: String,
    /// Device interface path used to open the interface.
    pub device_path: String,
    /// Bound service (expected to be `WinUSB`).
    pub service: Option<String>,
    /// Present PnP problem code, if any.
    pub problem_code: Option<u32>,
}

/// Structured guidance returned when the target interface is not bound to
/// WinUSB. No driver was changed to produce this status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnboundGuidance {
    /// Receiver family this interface belongs to.
    pub target: BulkTarget,
    /// Parsed USB identity.
    pub id: UsbInterfaceId,
    /// PnP device instance ID of the target child interface.
    pub device_instance_id: String,
    /// Service currently bound to the interface, if any.
    pub service: Option<String>,
    /// Present PnP problem code, if any.
    pub problem_code: Option<u32>,
    /// Human-readable description of the binding problem.
    pub problem: String,
    /// Whether the audio interface (`MI_01`) was observed on the same device.
    pub audio_interface_present: bool,
}

/// Result of probing the machine for a supported receiver Bulk interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkAccessStatus {
    /// The target interface exists and is bound to WinUSB; passive
    /// monitoring via [`WinUsbBulkReader::open`] can proceed.
    Ready(BulkInterface),
    /// The target interface exists but is not bound to WinUSB (for example
    /// Code 28). Nothing was changed; see [`render_unbound_guidance`].
    DriverNotBound(Box<UnboundGuidance>),
    /// No supported receiver data interface was found.
    NoSupportedDevice,
    /// Device enumeration itself failed.
    EnumerationFailed(String),
}

/// Describe a PnP problem code.
pub fn describe_problem(problem_code: Option<u32>, service: Option<&str>) -> String {
    match problem_code {
        None | Some(0) => match service {
            Some(service) if service.eq_ignore_ascii_case("winusb") => {
                "bound to WinUSB".to_string()
            }
            Some(service) => format!("bound to service '{service}' (not WinUSB)"),
            None => "no function driver is bound (no service)".to_string(),
        },
        Some(code) => format!("Code {code}: {}", problem_name(code)),
    }
}

fn problem_name(code: u32) -> &'static str {
    match code {
        1 => "CM_PROB_NOT_CONFIGURED",
        10 => "CM_PROB_FAILED_START",
        22 => "CM_PROB_DISABLED",
        24 => "CM_PROB_DEVICE_NOT_THERE",
        28 => "CM_PROB_FAILED_INSTALL (no driver installed)",
        31 => "CM_PROB_FAILED_ADD",
        32 => "CM_PROB_DISABLED_SERVICE",
        43 => "CM_PROB_FAILED_POST_START",
        _ => "unknown PnP problem",
    }
}

/// Statement that the audio interface (`MI_01`) is unaffected (Japanese + English).
pub fn audio_unaffected_statement(audio_interface_present: bool) -> String {
    if audio_interface_present {
        "音声インターフェース (MI_01 / USB Audio) はこのデバイスに存在し、影響を受けません。マイク音声は通常どおり利用できます。 / The audio interface (MI_01, USB Audio) is present and unaffected; microphone audio keeps working normally.".to_string()
    } else {
        "このツールは音声インターフェース (MI_01 / USB Audio) に一切アクセスしません。音声機能は影響を受けません。 / This tool never touches the audio interface (MI_01, USB Audio); audio is unaffected.".to_string()
    }
}

/// Manual Device Manager steps that the user may follow to restore the
/// WinUSB binding (Japanese + English). The tool itself never performs them.
pub fn restore_steps() -> Vec<String> {
    vec![
        "デバイスマネージャーを開く (Win+X → デバイスマネージャー)。 / Open Device Manager (Win+X → Device Manager).".to_string(),
        "「ほかのデバイス」または「ユニバーサル シリアル バス デバイス」から、上の「対象 / Target」に表示されたインスタンス ID の子インターフェースを探して右クリック。 / Under \"Other devices\" or \"Universal Serial Bus devices\", right-click the child interface whose instance ID matches the Target shown above.".to_string(),
        "「ドライバーの更新」→「コンピューター上のドライバーを参照」→「利用可能なドライバーの一覧から選択」を選ぶ。 / Choose \"Update driver\" → \"Browse my computer for drivers\" → \"Let me pick from a list of available drivers on my computer\".".to_string(),
        "「WinUSB デバイス」(winusb.inf) を選んでインストールする。一覧に無い場合は「ディスクを指定してインストール」で C:\\Windows\\INF\\winusb.inf を選ぶ。 / Select \"WinUSB Device\" (winusb.inf) and install; if it is not listed, use \"Have Disk\" and choose C:\\Windows\\INF\\winusb.inf.".to_string(),
        "インストール後、このコマンド (smb-diag watch-bulk) をもう一度実行する。 / After installation, run `smb-diag watch-bulk` again.".to_string(),
        "元に戻す場合: デバイスマネージャーでそのインターフェースの「ドライバーのアンインストール」を行い、レシーバーを再接続する。 / To revert: in Device Manager uninstall the driver for that interface and reconnect the receiver.".to_string(),
    ]
}

/// Render the bilingual guidance for an unbound target interface.
pub fn render_unbound_guidance(guidance: &UnboundGuidance) -> String {
    let mut out = String::new();
    out.push_str(
        "[!] パッシブ Bulk 監視は実行できません (ドライバーは変更していません) / Passive Bulk monitoring unavailable (no driver was changed)\n",
    );
    out.push_str(&format!(
        "  対象 / Target      : {} ({})\n",
        guidance.target.label(),
        guidance.device_instance_id
    ));
    out.push_str(&format!(
        "  VID:PID / MI       : {:04X}:{:04X} / MI_{:02X} (alt setting {})\n",
        guidance.id.vendor_id,
        guidance.id.product_id,
        guidance.target.interface_number(),
        guidance.target.alternate_setting()
    ));
    out.push_str(&format!(
        "  サービス / Service : {}\n",
        guidance.service.as_deref().unwrap_or("(なし / none)")
    ));
    out.push_str(&format!("  PnP 状態 / Status  : {}\n", guidance.problem));
    out.push_str(
        "  理由 / Reason      : このインターフェースは WinUSB にバインドされていません。 / This interface is not bound to WinUSB.\n",
    );
    out.push('\n');
    out.push_str(
        "このツールはドライバーのインストール・変更・置換を一切行いません。 / This tool never installs, changes, or replaces drivers.\n",
    );
    out.push_str(&audio_unaffected_statement(
        guidance.audio_interface_present,
    ));
    out.push('\n');
    out.push_str("\n復旧手順 (手動・任意) / Restore steps (manual, optional):\n");
    for (index, step) in restore_steps().iter().enumerate() {
        out.push_str(&format!("  {}. {}\n", index + 1, step));
    }
    out
}

/// Classify the probed PnP nodes and USB device interfaces into a
/// [`BulkAccessStatus`]. Pure function: no device is opened or modified.
pub fn classify_bulk_access(
    nodes: &[PnpNode],
    interfaces: &[UsbDeviceInterface],
) -> BulkAccessStatus {
    for target in BulkTarget::ALL {
        let Some(node) = nodes.iter().find(|node| target.matches(&node.id)) else {
            continue;
        };
        let bound = node
            .service
            .as_deref()
            .is_some_and(|service| service.eq_ignore_ascii_case("winusb"))
            && node.problem_code.unwrap_or(0) == 0;

        if bound {
            let matching = interfaces.iter().find(|interface| {
                target.matches(&interface.id)
                    && interface
                        .id
                        .instance
                        .eq_ignore_ascii_case(&node.id.instance)
            });
            if let Some(interface) = matching.or_else(|| {
                interfaces
                    .iter()
                    .find(|interface| target.matches(&interface.id))
            }) {
                return BulkAccessStatus::Ready(BulkInterface {
                    target,
                    id: node.id.clone(),
                    device_instance_id: node.instance_id.clone(),
                    device_path: interface.device_path.clone(),
                    service: node.service.clone(),
                    problem_code: None,
                });
            }
            return BulkAccessStatus::EnumerationFailed(format!(
                "{} is bound to WinUSB but no device interface path was found for {}",
                target.label(),
                node.instance_id
            ));
        }

        let audio_present = nodes.iter().any(|candidate| {
            candidate.id.vendor_id == node.id.vendor_id
                && candidate.id.product_id == node.id.product_id
                && candidate.id.mi == Some(AUDIO_INTERFACE_NUMBER)
        }) || interfaces.iter().any(|interface| {
            interface.id.vendor_id == node.id.vendor_id
                && interface.id.product_id == node.id.product_id
                && interface.id.mi == Some(AUDIO_INTERFACE_NUMBER)
        });

        return BulkAccessStatus::DriverNotBound(Box::new(UnboundGuidance {
            target,
            id: node.id.clone(),
            device_instance_id: node.instance_id.clone(),
            service: node.service.clone(),
            problem_code: node.problem_code,
            problem: describe_problem(node.problem_code, node.service.as_deref()),
            audio_interface_present: audio_present,
        }));
    }

    BulkAccessStatus::NoSupportedDevice
}

// ---------------------------------------------------------------------------
// Passive monitor (stream buffer -> DUML frames -> decoder + tracker)
// ---------------------------------------------------------------------------

/// Per-transmitter diagnostic view maintained from passively decoded frames.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxView {
    /// Whether the receiver reports a transmitter in this slot.
    pub present: bool,
    /// Transmitter serial.
    pub serial: Option<String>,
    /// Transmitter firmware version.
    pub firmware: Option<FirmwareVersion>,
    /// Battery gauge bits from the v2 status slot (0..=7; larger appears to be
    /// more depleted).
    pub battery_gauge: Option<u8>,
    /// Charging flag from the v2 status slot.
    pub charging: bool,
    /// Raw battery flags byte from the v2 status slot.
    pub battery_flags: Option<u8>,
    /// Mute flag (reference-decoder interpretation; undocumented by DJI).
    pub muted: bool,
    /// Noise cancelling enabled.
    pub noise_cancelling: bool,
    /// Low cut active.
    pub low_cut: bool,
    /// Gain in dB from the v2 status slot.
    pub gain_db: Option<i8>,
    /// Audio input level from the v1 heartbeat (when reported).
    pub audio_level: Option<u8>,
}

/// Aggregated read-only diagnostic view of one receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkView {
    /// Receiver model once identified.
    pub model: ReceiverModel,
    /// Hardware name from Get version or v2 identity.
    pub hardware_name: Option<String>,
    /// Product name from the v2 identity push.
    pub product_name: Option<String>,
    /// Receiver firmware.
    pub firmware: Option<FirmwareVersion>,
    /// Receiver serial.
    pub rx_serial: Option<String>,
    /// Receiver gain dial in dB from the v2 status push.
    pub rx_gain_db: Option<i8>,
    /// Monitoring gain in dB from the v2 status push.
    pub monitoring_gain_db: Option<i8>,
    /// Per-transmitter diagnostics, `[TX1, TX2]`.
    pub tx: [TxView; 2],
    /// Receiver-reported audio routing status.
    pub audio_routing: AudioRoutingStatus,
}

impl Default for BulkView {
    fn default() -> Self {
        Self {
            model: ReceiverModel::Unknown,
            hardware_name: None,
            product_name: None,
            firmware: None,
            rx_serial: None,
            rx_gain_db: None,
            monitoring_gain_db: None,
            tx: [TxView::default(), TxView::default()],
            audio_routing: AudioRoutingStatus::Unverified,
        }
    }
}

/// Result of feeding one Bulk IN chunk into the passive [`BulkMonitor`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BulkStep {
    /// Complete DUML frames parsed from this chunk.
    pub frames: u64,
    /// Events emitted by `ReceiverProtocolDecoder` for this chunk.
    pub events: Vec<AdapterEvent>,
    /// Unknown frames newly recorded by the `UnknownFrameTracker`.
    pub new_unknown_frames: Vec<UnknownFrameRecord>,
    /// Undocumented bit changes newly recorded by the `UnknownFrameTracker`.
    pub new_undocumented_changes: Vec<UndocumentedChange>,
}

impl BulkStep {
    /// Whether this chunk produced anything worth reporting.
    pub fn is_notable(&self) -> bool {
        !self.events.is_empty()
            || !self.new_unknown_frames.is_empty()
            || !self.new_undocumented_changes.is_empty()
    }
}

/// Passive Bulk stream monitor: buffers incoming bulk bytes, parses DUML
/// frames, and feeds them to `ReceiverProtocolDecoder` and its
/// `UnknownFrameTracker`. It never transmits anything.
pub struct BulkMonitor {
    rx_instance_id: String,
    parser: FrameParser,
    decoder: ReceiverProtocolDecoder,
    view: BulkView,
    frames_total: u64,
    tracker_unknown_seen: usize,
    tracker_changes_seen: usize,
}

impl BulkMonitor {
    /// Create an empty monitor for a receiver instance.
    pub fn new(rx_instance_id: impl Into<String>) -> Self {
        Self {
            rx_instance_id: rx_instance_id.into(),
            parser: FrameParser::new(),
            decoder: ReceiverProtocolDecoder::new("bulk-passive"),
            view: BulkView::default(),
            frames_total: 0,
            tracker_unknown_seen: 0,
            tracker_changes_seen: 0,
        }
    }

    /// Identifier passed to the underlying decoder.
    pub fn rx_instance_id(&self) -> &str {
        &self.rx_instance_id
    }

    /// Feed one Bulk IN transfer (arbitrary chunking) at `timestamp_ms`.
    pub fn feed(&mut self, bytes: &[u8], timestamp_ms: u64) -> BulkStep {
        let frames = self.parser.push_bytes(bytes);
        let events = self.decoder.feed_bytes(bytes, timestamp_ms);
        let mut step = BulkStep {
            frames: frames.len() as u64,
            events,
            ..BulkStep::default()
        };
        self.frames_total += step.frames;
        for frame in &frames {
            self.observe_frame(frame);
        }

        let tracker = self.decoder.tracker();
        let unknown = tracker.unknown_frames();
        if self.tracker_unknown_seen < unknown.len() {
            step.new_unknown_frames = unknown[self.tracker_unknown_seen..].to_vec();
            self.tracker_unknown_seen = unknown.len();
        }
        let changes = tracker.undocumented_changes();
        if self.tracker_changes_seen < changes.len() {
            step.new_undocumented_changes = changes[self.tracker_changes_seen..].to_vec();
            self.tracker_changes_seen = changes.len();
        }
        step
    }

    fn observe_frame(&mut self, frame: &DumlFrame) {
        match decode_incoming(frame) {
            Some(DecodedMessage::V2Status(status)) => {
                self.view.audio_routing = status.audio_routing_status();
                self.view.rx_gain_db = Some(status.rx_gain_db);
                self.view.monitoring_gain_db = Some(status.monitoring_gain_db);
                for (index, view) in self.view.tx.iter_mut().enumerate() {
                    view.present = status.connected_tx_mask & (1 << index) != 0;
                }
                for slot in &status.slots {
                    let Some(index) = unit_to_index(slot.unit) else {
                        continue;
                    };
                    let view = &mut self.view.tx[index];
                    view.battery_gauge = slot.battery_gauge;
                    view.charging = slot.charging;
                    view.battery_flags = Some(slot.battery_flags);
                    view.muted = slot.muted;
                    view.noise_cancelling = slot.noise_cancelling_enabled;
                    view.low_cut = slot.low_cut;
                    view.gain_db = Some(slot.gain_db);
                }
            }
            Some(DecodedMessage::V1Heartbeat(heartbeat)) => {
                self.view.audio_routing = heartbeat.rx.audio_routing_status();
                self.view.firmware = Some(heartbeat.rx.firmware);
                if let Some(serial) = &heartbeat.rx.serial {
                    self.view.rx_serial = Some(serial.clone());
                }
                for slot in &heartbeat.tx {
                    let index = tx_index(slot.slot);
                    let view = &mut self.view.tx[index];
                    view.present = slot.present;
                    view.noise_cancelling = slot.noise_cancelling_enabled();
                    view.low_cut = slot.low_cut_active();
                    if slot.present {
                        view.audio_level = slot.audio_level;
                        view.firmware = slot.firmware;
                        if let Some(serial) = &slot.serial {
                            view.serial = Some(serial.clone());
                        }
                    }
                }
            }
            Some(DecodedMessage::VersionResponse(response)) => {
                self.view.hardware_name = Some(response.hardware_name.clone());
                self.view.firmware = Some(response.firmware);
                self.view.model = classify_receiver_model(
                    Some(response.hardware_name.as_str()),
                    self.view.product_name.as_deref(),
                );
            }
            Some(DecodedMessage::V2Identity(identity)) => {
                for unit in &identity.units {
                    if unit.is_receiver() {
                        if let Some(serial) = &unit.serial {
                            self.view.rx_serial = Some(serial.clone());
                        }
                        if let Some(firmware) = unit.firmware {
                            self.view.firmware = Some(firmware);
                        }
                        if let Some(product) = &unit.product_name {
                            self.view.product_name = Some(product.clone());
                            self.view.model = classify_receiver_model(
                                self.view.hardware_name.as_deref(),
                                Some(product),
                            );
                        }
                    } else if let Some(slot) = unit.tx_slot() {
                        let view = &mut self.view.tx[tx_index(slot)];
                        if let Some(serial) = &unit.serial {
                            view.serial = Some(serial.clone());
                        }
                        if let Some(firmware) = unit.firmware {
                            view.firmware = Some(firmware);
                        }
                    }
                }
            }
            Some(DecodedMessage::V2Level(_)) | Some(DecodedMessage::V2KeepAlive) | None => {}
        }
    }

    /// Current read-only diagnostic view.
    pub fn view(&self) -> &BulkView {
        &self.view
    }

    /// The decoder's `UnknownFrameTracker`.
    pub fn tracker(&self) -> &UnknownFrameTracker {
        self.decoder.tracker()
    }

    /// Total number of complete DUML frames parsed so far.
    pub fn frames_total(&self) -> u64 {
        self.frames_total
    }

    /// Bytes discarded by the stream parser as noise.
    pub fn discarded_bytes(&self) -> u64 {
        self.decoder.discarded_bytes()
    }
}

fn unit_to_index(unit: u8) -> Option<usize> {
    match unit {
        1 => Some(0),
        2 => Some(1),
        _ => None,
    }
}

fn tx_index(slot: TxSlot) -> usize {
    match slot {
        TxSlot::Tx1 => 0,
        TxSlot::Tx2 => 1,
    }
}

// ---------------------------------------------------------------------------
// Windows enumeration (read-only SetupAPI / Configuration Manager queries)
// ---------------------------------------------------------------------------

/// Probe the machine for a supported receiver Bulk interface.
///
/// This only queries PnP state and device interfaces; it never opens a device,
/// changes a driver, or sends anything.
pub fn probe_bulk_access() -> BulkAccessStatus {
    let nodes = match enumerate_pnp_nodes() {
        Ok(nodes) => nodes,
        Err(error) => return BulkAccessStatus::EnumerationFailed(error),
    };
    let interfaces = match enumerate_usb_device_interfaces() {
        Ok(interfaces) => interfaces,
        Err(error) => return BulkAccessStatus::EnumerationFailed(error),
    };
    classify_bulk_access(&nodes, &interfaces)
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pcwstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

unsafe fn device_instance_id(set: HDEVINFO, info: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut required = 0u32;
    SetupDiGetDeviceInstanceIdW(set, info, Some(&mut buffer[..]), Some(&mut required)).ok()?;
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

unsafe fn registry_property_string(
    set: HDEVINFO,
    info: &SP_DEVINFO_DATA,
    property: SETUP_DI_REGISTRY_PROPERTY,
) -> Option<String> {
    let mut property_type = 0u32;
    let mut required = 0u32;
    let _ = SetupDiGetDeviceRegistryPropertyW(
        set,
        info,
        property,
        Some(&mut property_type),
        None,
        Some(&mut required),
    );
    if required == 0 {
        return None;
    }
    let mut buffer = vec![0u8; required as usize];
    SetupDiGetDeviceRegistryPropertyW(
        set,
        info,
        property,
        Some(&mut property_type),
        Some(&mut buffer),
        Some(&mut required),
    )
    .ok()?;
    let (chunks, _remainder) = buffer.as_chunks::<2>();
    let units: Vec<u16> = chunks
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    let len = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..len]);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

unsafe fn devnode_problem(instance_id: &str) -> Option<u32> {
    let wide = to_wide(instance_id);
    let mut devinst = 0u32;
    if CM_Locate_DevNodeW(
        &mut devinst,
        PCWSTR(wide.as_ptr()),
        CM_LOCATE_DEVNODE_NORMAL,
    ) != CR_SUCCESS
    {
        return None;
    }
    let mut status = CM_DEVNODE_STATUS_FLAGS(0);
    let mut problem = CM_PROB(0);
    if CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) != CR_SUCCESS {
        return None;
    }
    if status.0 & DN_HAS_PROBLEM.0 != 0 {
        Some(problem.0)
    } else {
        Some(0)
    }
}

fn enumerate_pnp_nodes() -> Result<Vec<PnpNode>, String> {
    unsafe {
        // Only devices enumerated by the USB bus driver can match
        // (`parse_usb_interface_id` accepts `USB\VID_...` ids and nothing
        // else), so only those are listed instead of every device of the
        // machine.
        let set = SetupDiGetClassDevsW(
            None,
            windows::core::w!("USB"),
            HWND::default(),
            DIGCF_PRESENT | DIGCF_ALLCLASSES,
        )
        .map_err(|error| format!("SetupDiGetClassDevsW(USB devices): {error}"))?;
        let mut nodes = Vec::new();
        for index in 0..4096u32 {
            let mut info = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(set, index, &mut info).is_err() {
                break;
            }
            let Some(instance_id) = device_instance_id(set, &info) else {
                continue;
            };
            let Some(id) = parse_usb_interface_id(&instance_id) else {
                continue;
            };
            if id.vendor_id != DJI_VENDOR_ID {
                continue;
            }
            let service = registry_property_string(set, &info, SPDRP_SERVICE);
            let problem_code = devnode_problem(&instance_id);
            nodes.push(PnpNode {
                id,
                instance_id,
                service,
                problem_code,
            });
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        Ok(nodes)
    }
}

fn enumerate_usb_device_interfaces() -> Result<Vec<UsbDeviceInterface>, String> {
    unsafe {
        let guid = GUID_DEVINTERFACE_USB_DEVICE;
        let set = SetupDiGetClassDevsW(
            Some(&guid as *const GUID),
            PCWSTR::null(),
            HWND::default(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .map_err(|error| format!("SetupDiGetClassDevsW(USB device interfaces): {error}"))?;
        let mut interfaces = Vec::new();
        for index in 0..4096u32 {
            let mut data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(set, None, &guid, index, &mut data).is_err() {
                break;
            }
            let mut required = 0u32;
            let _ =
                SetupDiGetDeviceInterfaceDetailW(set, &data, None, 0, Some(&mut required), None);
            if required < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                continue;
            }
            let mut buffer = vec![0u8; required as usize];
            let detail = buffer.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &data, Some(detail), required, None, None)
                .is_err()
            {
                continue;
            }
            let path = pcwstr_to_string((*detail).DevicePath.as_ptr());
            let Some(id) = parse_usb_interface_id(&path) else {
                continue;
            };
            if id.vendor_id != DJI_VENDOR_ID {
                continue;
            }
            interfaces.push(UsbDeviceInterface {
                id,
                device_path: path,
            });
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        Ok(interfaces)
    }
}

// ---------------------------------------------------------------------------
// WinUSB Bulk reader (passive by default)
// ---------------------------------------------------------------------------

/// Error returned by the WinUSB Bulk transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkError {
    /// `CreateFileW` on the device interface path failed.
    OpenFailed(String),
    /// A WinUSB API call returned an error.
    WinUsbCall {
        /// Name of the WinUSB API that failed.
        call: &'static str,
        /// Error text.
        detail: String,
    },
    /// The interface does not expose a usable Bulk endpoint.
    EndpointMissing(String),
    /// A Bulk OUT write transferred fewer bytes than requested.
    ShortWrite {
        /// Number of bytes that should have been written.
        expected: usize,
        /// Number of bytes actually written.
        written: usize,
    },
    /// The target interface is not available for monitoring.
    NotAvailable(String),
}

impl fmt::Display for BulkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpenFailed(detail) => write!(f, "failed to open Bulk interface: {detail}"),
            Self::WinUsbCall { call, detail } => write!(f, "{call} failed: {detail}"),
            Self::EndpointMissing(detail) => write!(f, "Bulk endpoint missing: {detail}"),
            Self::ShortWrite { expected, written } => {
                write!(
                    f,
                    "short Bulk write: expected {expected} bytes, wrote {written}"
                )
            }
            Self::NotAvailable(detail) => write!(f, "Bulk interface unavailable: {detail}"),
        }
    }
}

impl std::error::Error for BulkError {}

/// Summary of a passive monitoring run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BulkPumpSummary {
    /// Number of non-empty Bulk IN transfers received.
    pub reads: u64,
    /// Total bytes received.
    pub bytes_received: u64,
    /// Total complete DUML frames parsed.
    pub frames: u64,
    /// Unknown frames observed by the tracker.
    pub unknown_frames: u64,
    /// Undocumented bit changes recorded by the tracker.
    pub undocumented_changes: usize,
}

/// Passive WinUSB Bulk reader/writer for one DJI receiver interface.
///
/// The default monitoring path only reads. The only transmit path is
/// [`WinUsbBulkReader::send_allowlisted`], which accepts an
/// [`AllowlistedCommandFrame`] and nothing else.
pub struct WinUsbBulkReader {
    handle: HANDLE,
    winusb: WINUSB_INTERFACE_HANDLE,
    interface: BulkInterface,
    bulk_in_pipe: u8,
    bulk_out_pipe: Option<u8>,
    alt_setting: u8,
    sends: u64,
}

impl WinUsbBulkReader {
    /// Open the target interface and prepare passive Bulk IN reads.
    ///
    /// This opens the device interface path, initializes WinUSB, selects the
    /// target alternate setting when needed, and configures the Bulk IN pipe
    /// timeout. No bytes are transmitted and no driver is modified.
    pub fn open(interface: &BulkInterface) -> Result<Self, BulkError> {
        unsafe {
            let wide_path = to_wide(&interface.device_path);
            let handle = CreateFileW(
                PCWSTR(wide_path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                HANDLE::default(),
            )
            .map_err(|error| {
                BulkError::OpenFailed(format!(
                    "CreateFileW({}) failed: {error}",
                    interface.device_path
                ))
            })?;

            let mut winusb = WINUSB_INTERFACE_HANDLE::default();
            if let Err(error) = WinUsb_Initialize(handle, &mut winusb) {
                let _ = CloseHandle(handle);
                return Err(BulkError::WinUsbCall {
                    call: "WinUsb_Initialize",
                    detail: error.to_string(),
                });
            }

            match configure_interface(winusb, interface.target) {
                Ok((bulk_in_pipe, bulk_out_pipe, alt_setting)) => Ok(Self {
                    handle,
                    winusb,
                    interface: interface.clone(),
                    bulk_in_pipe,
                    bulk_out_pipe,
                    alt_setting,
                    sends: 0,
                }),
                Err(error) => {
                    let _ = WinUsb_Free(winusb);
                    let _ = CloseHandle(handle);
                    Err(error)
                }
            }
        }
    }

    /// The interface this reader is bound to.
    pub fn interface(&self) -> &BulkInterface {
        &self.interface
    }

    /// Bulk IN pipe id (endpoint address, for example `0x84`).
    pub fn bulk_in_pipe(&self) -> u8 {
        self.bulk_in_pipe
    }

    /// Bulk OUT pipe id, if the interface advertises one (for example `0x04`).
    pub fn bulk_out_pipe(&self) -> Option<u8> {
        self.bulk_out_pipe
    }

    /// Alternate setting currently selected for the interface.
    pub fn alternate_setting(&self) -> u8 {
        self.alt_setting
    }

    /// Number of allowlisted frames transmitted through this reader.
    pub fn sends(&self) -> u64 {
        self.sends
    }

    /// Read one Bulk IN transfer.
    ///
    /// Returns `Ok(None)` when the configured transfer timeout elapses without
    /// data. Nothing is transmitted.
    pub fn read_bulk(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, BulkError> {
        let mut transferred = 0u32;
        let result = unsafe {
            WinUsb_ReadPipe(
                self.winusb,
                self.bulk_in_pipe,
                Some(buffer),
                Some(&mut transferred),
                None,
            )
        };
        match result {
            Ok(()) => Ok(Some(transferred as usize)),
            Err(error) if error.code().0 == HRESULT_SEM_TIMEOUT => Ok(None),
            Err(error) => Err(BulkError::WinUsbCall {
                call: "WinUsb_ReadPipe",
                detail: error.to_string(),
            }),
        }
    }

    /// Passively read Bulk IN transfers until `duration` elapses, feeding each
    /// chunk into `monitor` and invoking `on_step` with the monitor and the
    /// step for every received chunk. Nothing is transmitted.
    pub fn pump_passive(
        &mut self,
        monitor: &mut BulkMonitor,
        duration: Duration,
        on_step: &mut dyn FnMut(&BulkMonitor, &BulkStep),
    ) -> Result<BulkPumpSummary, BulkError> {
        let start = Instant::now();
        let deadline = start + duration;
        let mut summary = BulkPumpSummary::default();
        let mut buffer = vec![0u8; BULK_READ_BUFFER_SIZE];
        loop {
            if Instant::now() >= deadline {
                break;
            }
            match self.read_bulk(&mut buffer)? {
                None | Some(0) => continue,
                Some(read) => {
                    summary.reads += 1;
                    summary.bytes_received += read as u64;
                    let timestamp_ms = start.elapsed().as_millis() as u64;
                    let step = monitor.feed(&buffer[..read], timestamp_ms);
                    summary.frames += step.frames;
                    let tracker = monitor.tracker();
                    summary.unknown_frames = tracker.unknown_frame_count();
                    summary.undocumented_changes = tracker.undocumented_changes().len();
                    on_step(monitor, &step);
                }
            }
        }
        Ok(summary)
    }

    /// Transmit an allowlisted read-only command frame (for example the
    /// `Get version` request).
    ///
    /// The type system guarantees that only frames built through
    /// [`AllowlistedCommandFrame`] can reach this method; arbitrary byte
    /// sequences cannot be sent through this layer.
    pub fn send_allowlisted(
        &mut self,
        frame: &AllowlistedCommandFrame,
    ) -> Result<usize, BulkError> {
        let out_pipe = self.bulk_out_pipe.ok_or_else(|| {
            BulkError::EndpointMissing(format!(
                "{} does not advertise a Bulk OUT endpoint",
                self.interface.target.label()
            ))
        })?;
        let bytes = frame.bytes();
        let mut transferred = 0u32;
        unsafe { WinUsb_WritePipe(self.winusb, out_pipe, bytes, Some(&mut transferred), None) }
            .map_err(|error| BulkError::WinUsbCall {
                call: "WinUsb_WritePipe",
                detail: error.to_string(),
            })?;
        self.sends += 1;
        if transferred as usize != bytes.len() {
            return Err(BulkError::ShortWrite {
                expected: bytes.len(),
                written: transferred as usize,
            });
        }
        Ok(transferred as usize)
    }
}

impl Drop for WinUsbBulkReader {
    fn drop(&mut self) {
        unsafe {
            if self.winusb.0 != 0 {
                let _ = WinUsb_Free(self.winusb);
            }
            let _ = CloseHandle(self.handle);
        }
    }
}

unsafe fn configure_interface(
    winusb: WINUSB_INTERFACE_HANDLE,
    target: BulkTarget,
) -> Result<(u8, Option<u8>, u8), BulkError> {
    let desired_alt = target.alternate_setting();
    let mut current_alt = 0u8;
    WinUsb_GetCurrentAlternateSetting(winusb, &mut current_alt).map_err(|error| {
        BulkError::WinUsbCall {
            call: "WinUsb_GetCurrentAlternateSetting",
            detail: error.to_string(),
        }
    })?;
    if current_alt != desired_alt {
        WinUsb_SetCurrentAlternateSetting(winusb, desired_alt).map_err(|error| {
            BulkError::WinUsbCall {
                call: "WinUsb_SetCurrentAlternateSetting",
                detail: error.to_string(),
            }
        })?;
    }

    let mut descriptor = USB_INTERFACE_DESCRIPTOR::default();
    WinUsb_QueryInterfaceSettings(winusb, desired_alt, &mut descriptor).map_err(|error| {
        BulkError::WinUsbCall {
            call: "WinUsb_QueryInterfaceSettings",
            detail: error.to_string(),
        }
    })?;

    let mut bulk_in = None;
    let mut bulk_out = None;
    for index in 0..descriptor.bNumEndpoints {
        let mut pipe = WINUSB_PIPE_INFORMATION::default();
        WinUsb_QueryPipe(winusb, desired_alt, index, &mut pipe).map_err(|error| {
            BulkError::WinUsbCall {
                call: "WinUsb_QueryPipe",
                detail: error.to_string(),
            }
        })?;
        if pipe.PipeType != UsbdPipeTypeBulk {
            continue;
        }
        let id = pipe.PipeId;
        if id & 0x80 != 0 && bulk_in.is_none() {
            bulk_in = Some(id);
        } else if id & 0x80 == 0 && bulk_out.is_none() {
            bulk_out = Some(id);
        }
    }

    let bulk_in = bulk_in.ok_or_else(|| {
        BulkError::EndpointMissing(format!(
            "{} (MI_{:02X}, alt {}) has no Bulk IN endpoint",
            target.label(),
            target.interface_number(),
            desired_alt
        ))
    })?;

    let timeout = DEFAULT_READ_TIMEOUT_MS;
    WinUsb_SetPipePolicy(
        winusb,
        bulk_in,
        PIPE_TRANSFER_TIMEOUT,
        size_of::<u32>() as u32,
        &timeout as *const u32 as *const c_void,
    )
    .map_err(|error| BulkError::WinUsbCall {
        call: "WinUsb_SetPipePolicy",
        detail: error.to_string(),
    })?;

    Ok((bulk_in, bulk_out, desired_alt))
}

// ---------------------------------------------------------------------------
// Tests (pure logic and passive monitor; no hardware required)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY_2TX: &str = "55 B8 04 CE 5A 02 00 03 00 5B 03 03 A8 00 01 00 00 00 00 12 01 00 00 02 52 58 30 30 30 30 30 30 30 30 30 30 30 31 04 00 00 00 00 06 41 31 42 32 43 33 06 00 00 00 00 0C 44 4A 49 20 4D 69 63 20 4D 69 6E 69 01 01 00 00 00 12 0A 00 01 03 54 58 31 30 30 30 30 30 30 30 30 30 30 31 04 01 00 00 00 06 44 34 45 35 46 36 06 01 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 01 02 00 00 00 12 0B 00 02 04 54 58 32 30 30 30 30 30 30 30 30 30 30 31 04 02 00 00 00 06 41 37 42 38 43 39 06 02 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 22 19";
    const STATUS_2TX: &str = "55 76 04 A6 5A 02 00 00 00 5B 03 03 66 00 03 00 00 00 00 20 28 35 F4 00 00 00 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 03 00 00 00 52 00 00 00 02 01 00 00 00 1A 84 2B 04 30 00 78 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 02 02 00 00 00 1A 00 34 00 01 00 78 00 FA 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 08 47";
    const VERRESP_DM203: &str = "55 2B 04 58 5A 02 00 01 80 00 01 00 01 44 4D 32 30 33 5F 52 58 00 00 00 00 00 00 00 00 10 05 19 63 0A 00 01 03 01 00 00 00 0E 88";
    const UNKNOWN_PROTOCOL_FRAME: &str = "55 0E 04 66 5A 02 00 09 00 5B 05 03 67 C9";

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|token| u8::from_str_radix(token, 16).expect("valid hex token"))
            .collect()
    }

    fn crc16_v2(bytes: &[u8]) -> u16 {
        let mut crc: u16 = 0x3692;
        for &byte in bytes {
            crc ^= u16::from(byte);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0x8408;
                } else {
                    crc >>= 1;
                }
            }
        }
        crc
    }

    fn edited_frame(template_hex: &str, edits: &[(usize, u8)]) -> DumlFrame {
        let mut bytes = hex_to_bytes(template_hex);
        for &(offset, value) in edits {
            bytes[offset] = value;
        }
        let body_len = bytes.len() - 2;
        let crc = crc16_v2(&bytes[..body_len]);
        bytes[body_len..].copy_from_slice(&crc.to_le_bytes());
        DumlFrame::parse(&bytes).expect("edited fixture is a valid frame")
    }

    fn pnp_node(instance_id: &str, service: Option<&str>, problem: Option<u32>) -> PnpNode {
        PnpNode {
            id: parse_usb_interface_id(instance_id).expect("valid USB instance id"),
            instance_id: instance_id.to_string(),
            service: service.map(str::to_string),
            problem_code: problem,
        }
    }

    fn usb_interface(path: &str) -> UsbDeviceInterface {
        UsbDeviceInterface {
            id: parse_usb_interface_id(path).expect("valid USB interface path"),
            device_path: path.to_string(),
        }
    }

    const STD_NODE: &str = "USB\\VID_2CA3&PID_4015&MI_04\\5&2f1c3d4e&0&0004";
    const STD_PATH: &str = "\\\\?\\usb#vid_2ca3&pid_4015&mi_04#5&2f1c3d4e&0&0004#{a5dcbf10-6530-11d2-901f-00c04fb951ed}";
    const AUDIO_NODE: &str = "USB\\VID_2CA3&PID_4015&MI_01\\5&2f1c3d4e&0&0001";
    const MOBILE_NODE: &str = "USB\\VID_2CA3&PID_4011&MI_06\\6&1a2b3c4d&0&0006";
    const MOBILE_PATH: &str = "\\\\?\\usb#vid_2ca3&pid_4011&mi_06#6&1a2b3c4d&0&0006#{a5dcbf10-6530-11d2-901f-00c04fb951ed}";

    #[test]
    fn targets_map_to_expected_interfaces_and_alternate_settings() {
        assert_eq!(
            BulkTarget::from_usb_ids(DJI_VENDOR_ID, 0x4015),
            Some(BulkTarget::StandardRx)
        );
        assert_eq!(
            BulkTarget::from_usb_ids(DJI_VENDOR_ID, 0x4115),
            Some(BulkTarget::StandardRx)
        );
        assert_eq!(
            BulkTarget::from_usb_ids(DJI_VENDOR_ID, 0x4011),
            Some(BulkTarget::MobileRx)
        );
        assert_eq!(BulkTarget::from_usb_ids(0x1234, 0x4015), None);
        assert_eq!(BulkTarget::from_usb_ids(DJI_VENDOR_ID, 0x4016), None);

        assert_eq!(BulkTarget::StandardRx.interface_number(), 4);
        assert_eq!(BulkTarget::StandardRx.alternate_setting(), 1);
        assert_eq!(BulkTarget::MobileRx.interface_number(), 6);
        assert_eq!(BulkTarget::MobileRx.alternate_setting(), 0);
        assert_eq!(BulkTarget::StandardRx.product_ids(), &[0x4015, 0x4115]);
        assert_eq!(BulkTarget::MobileRx.product_ids(), &[0x4011]);
    }

    #[test]
    fn parses_pnp_instance_ids_and_device_interface_paths() {
        let node = parse_usb_interface_id(STD_NODE).expect("instance id parses");
        assert_eq!(node.vendor_id, DJI_VENDOR_ID);
        assert_eq!(node.product_id, 0x4015);
        assert_eq!(node.mi, Some(4));
        assert_eq!(node.instance, "5&2f1c3d4e&0&0004");

        let path = parse_usb_interface_id(STD_PATH).expect("interface path parses");
        assert_eq!(path, node);
        assert!(BulkTarget::StandardRx.matches(&path));
        assert!(!BulkTarget::MobileRx.matches(&path));

        let mobile = parse_usb_interface_id(MOBILE_PATH).expect("mobile path parses");
        assert_eq!(mobile.mi, Some(6));
        assert_eq!(mobile.instance, "6&1a2b3c4d&0&0006");
        assert!(BulkTarget::MobileRx.matches(&mobile));
        assert!(!BulkTarget::StandardRx.matches(&mobile));

        let audio = parse_usb_interface_id(AUDIO_NODE).expect("audio node parses");
        assert_eq!(audio.mi, Some(AUDIO_INTERFACE_NUMBER));
        assert!(!BulkTarget::StandardRx.matches(&audio));
        assert!(!BulkTarget::MobileRx.matches(&audio));

        assert!(parse_usb_interface_id("PCI\\VEN_8086&DEV_1234").is_none());
        assert!(
            parse_usb_interface_id("USB\\VID_2CA3&PID_4015\\5&2f1c3d4e&0&0000")
                .is_some_and(|id| id.mi.is_none())
        );
        assert!(parse_usb_interface_id("USB\\VID_ZZZZ&PID_4015\\x").is_none());
    }

    #[test]
    fn unbound_target_returns_guidance_without_touching_drivers() {
        let nodes = vec![
            pnp_node(AUDIO_NODE, Some("usbaudio"), Some(0)),
            pnp_node(STD_NODE, None, Some(28)),
        ];
        let interfaces = vec![usb_interface(STD_PATH)];

        let status = classify_bulk_access(&nodes, &interfaces);
        let BulkAccessStatus::DriverNotBound(guidance) = status else {
            panic!("expected DriverNotBound, got {status:?}");
        };
        assert_eq!(guidance.target, BulkTarget::StandardRx);
        assert_eq!(guidance.device_instance_id, STD_NODE);
        assert_eq!(guidance.problem_code, Some(28));
        assert!(guidance.problem.contains("Code 28"));
        assert!(guidance.problem.contains("CM_PROB_FAILED_INSTALL"));
        assert!(guidance.service.is_none());
        assert!(guidance.audio_interface_present);

        let text = render_unbound_guidance(&guidance);
        assert!(text.contains(STD_NODE));
        assert!(text.contains("MI_04"));
        assert!(text.contains("MI_01"));
        assert!(text.contains("WinUSB"));
        assert!(text.contains("Code 28"));
        assert!(text.contains("ドライバーは変更していません"));
        assert!(text.contains("no driver was changed"));
        assert!(text.contains("影響を受けません"));
        assert!(text.contains("unaffected"));
        assert!(text.contains("Restore steps"));
        assert!(text.contains("デバイスマネージャー"));
        assert!(text.contains("Device Manager"));
        for step in restore_steps() {
            assert!(text.contains(&step));
        }
    }

    #[test]
    fn bound_target_with_interface_path_is_ready() {
        let nodes = vec![
            pnp_node(AUDIO_NODE, Some("usbaudio"), Some(0)),
            pnp_node(STD_NODE, Some("WinUSB"), Some(0)),
        ];
        let interfaces = vec![usb_interface(STD_PATH)];

        let status = classify_bulk_access(&nodes, &interfaces);
        let BulkAccessStatus::Ready(interface) = status else {
            panic!("expected Ready, got {status:?}");
        };
        assert_eq!(interface.target, BulkTarget::StandardRx);
        assert_eq!(interface.device_instance_id, STD_NODE);
        assert_eq!(interface.device_path, STD_PATH);
        assert_eq!(interface.service.as_deref(), Some("WinUSB"));
        assert_eq!(interface.problem_code, None);
        assert_eq!(interface.id.instance, "5&2f1c3d4e&0&0004");
    }

    #[test]
    fn mobile_rx_is_detected_on_mi_06() {
        let nodes = vec![pnp_node(MOBILE_NODE, Some("WinUSB"), Some(0))];
        let interfaces = vec![usb_interface(MOBILE_PATH)];
        let status = classify_bulk_access(&nodes, &interfaces);
        let BulkAccessStatus::Ready(interface) = status else {
            panic!("expected Ready for mobile RX, got {status:?}");
        };
        assert_eq!(interface.target, BulkTarget::MobileRx);
        assert_eq!(interface.id.mi, Some(6));
    }

    #[test]
    fn unbound_mobile_rx_without_audio_node_reports_no_audio_presence() {
        let nodes = vec![pnp_node(MOBILE_NODE, None, Some(28))];
        let status = classify_bulk_access(&nodes, &[]);
        let BulkAccessStatus::DriverNotBound(guidance) = status else {
            panic!("expected DriverNotBound, got {status:?}");
        };
        assert_eq!(guidance.target, BulkTarget::MobileRx);
        assert!(!guidance.audio_interface_present);
        let text = render_unbound_guidance(&guidance);
        assert!(text.contains("MI_01"));
        assert!(text.contains("影響を受けません"));
        assert!(!text.contains("はこのデバイスに存在し"));
    }

    #[test]
    fn unrelated_and_missing_devices_yield_no_supported_device() {
        let nodes = vec![
            pnp_node(AUDIO_NODE, Some("usbaudio"), Some(0)),
            pnp_node("USB\\VID_1234&PID_5678\\1", Some("usbccgp"), Some(0)),
        ];
        let interfaces = vec![usb_interface(
            "\\\\?\\usb#vid_1234&pid_5678#1#{a5dcbf10-6530-11d2-901f-00c04fb951ed}",
        )];
        assert_eq!(
            classify_bulk_access(&nodes, &interfaces),
            BulkAccessStatus::NoSupportedDevice
        );
        assert_eq!(
            classify_bulk_access(&[], &[]),
            BulkAccessStatus::NoSupportedDevice
        );
    }

    #[test]
    fn bound_without_interface_path_is_reported_as_enumeration_failure() {
        let nodes = vec![pnp_node(STD_NODE, Some("WinUSB"), Some(0))];
        let status = classify_bulk_access(&nodes, &[]);
        match status {
            BulkAccessStatus::EnumerationFailed(message) => {
                assert!(message.contains("WinUSB"));
                assert!(message.contains(STD_NODE));
            }
            other => panic!("expected EnumerationFailed, got {other:?}"),
        }
    }

    #[test]
    fn monitor_tracks_model_serials_and_battery_from_passive_frames() {
        let mut monitor = BulkMonitor::new("test-rx");
        let identity = hex_to_bytes(IDENTITY_2TX);
        let status = hex_to_bytes(STATUS_2TX);
        let version = hex_to_bytes(VERRESP_DM203);

        // Chunk 1: identity push, split across two Bulk transfers.
        let (first, second) = identity.split_at(37);
        let step_a = monitor.feed(first, 10);
        assert_eq!(step_a.frames, 0);
        let step_b = monitor.feed(second, 20);
        assert_eq!(step_b.frames, 1);
        assert!(step_b.new_unknown_frames.is_empty());
        assert_eq!(monitor.view().rx_serial.as_deref(), Some("RX000000000001"));
        assert_eq!(
            monitor.view().tx[0].serial.as_deref(),
            Some("TX100000000001")
        );
        assert_eq!(
            monitor.view().tx[1].serial.as_deref(),
            Some("TX200000000001")
        );

        // Chunk 2: status push and version response together.
        let mut combined = status.clone();
        combined.extend_from_slice(&version);
        let step_c = monitor.feed(&combined, 30);
        assert_eq!(step_c.frames, 2);
        assert_eq!(monitor.frames_total(), 3);

        let view = monitor.view();
        assert_eq!(view.model, ReceiverModel::MicMini2S);
        assert_eq!(view.hardware_name.as_deref(), Some("DM203_RX"));
        assert!(view.tx[0].present);
        assert!(view.tx[1].present);
        assert!(view.tx[0].battery_flags.is_some());
        assert!(view.tx[1].battery_flags.is_some());
        assert!(view.tx[0].battery_gauge.is_some());
        assert!(view.tx[0].gain_db.is_some());
        assert_ne!(view.audio_routing, AudioRoutingStatus::Unverified);

        // The view must agree with the public decoder for the same frames.
        let tracker = monitor.tracker();
        assert_eq!(tracker.unknown_frame_count(), 0);
        assert_eq!(tracker.known_frame_count(), 3);
        assert!(tracker.undocumented_changes().is_empty());
        assert_eq!(monitor.discarded_bytes(), 0);
    }

    #[test]
    fn monitor_survives_noise_and_arbitrary_chunking() {
        let mut monitor = BulkMonitor::new("test-rx");
        let mut stream = vec![0x00, 0x13, 0x37, 0xFF];
        stream.extend_from_slice(&hex_to_bytes(IDENTITY_2TX));
        stream.extend_from_slice(&[0x55, 0x00]);
        stream.extend_from_slice(&hex_to_bytes(STATUS_2TX));
        stream.extend_from_slice(&hex_to_bytes(VERRESP_DM203));

        let mut total_frames = 0;
        for chunk in stream.chunks(7) {
            let step = monitor.feed(chunk, 100);
            total_frames += step.frames;
        }
        assert_eq!(total_frames, 3);
        assert_eq!(monitor.frames_total(), 3);
        assert_eq!(monitor.view().model, ReceiverModel::MicMini2S);
        assert_eq!(monitor.view().rx_serial.as_deref(), Some("RX000000000001"));
        assert!(monitor.discarded_bytes() >= 1);
    }

    #[test]
    fn monitor_reports_unknown_frames_as_they_arrive() {
        let mut monitor = BulkMonitor::new("test-rx");
        let first = monitor.feed(&hex_to_bytes(UNKNOWN_PROTOCOL_FRAME), 500);
        assert_eq!(first.frames, 1);
        assert_eq!(first.new_unknown_frames.len(), 1);
        assert_eq!(first.new_unknown_frames[0].cmd_set, 0x5b);
        assert_eq!(first.new_unknown_frames[0].cmd_id, 0x05);
        assert!(first.is_notable());
        assert_eq!(monitor.tracker().unknown_frame_count(), 1);

        // Known frames do not add new unknown records.
        let second = monitor.feed(&hex_to_bytes(VERRESP_DM203), 600);
        assert!(second.new_unknown_frames.is_empty());
        assert_eq!(monitor.tracker().unknown_frame_count(), 1);
    }

    #[test]
    fn monitor_reports_undocumented_bit_changes_as_they_arrive() {
        let mut monitor = BulkMonitor::new("test-rx");
        monitor.feed(&hex_to_bytes(STATUS_2TX), 100);

        let changed = edited_frame(
            STATUS_2TX,
            &[
                (20, 0x08),
                (21, 0x31),
                (22, 0x00),
                (27, 0x03),
                (48, 0x10),
                (45, 0x40),
                (58, 0x82),
                (58 + 3, 0xA0),
                (58 + 7, 0x07),
            ],
        );
        let step = monitor.feed(changed.bytes(), 200);
        assert_eq!(step.new_undocumented_changes.len(), 4);
        let offsets: Vec<usize> = step
            .new_undocumented_changes
            .iter()
            .map(|change| change.offset)
            .collect();
        assert_eq!(offsets, vec![45, 58, 61, 65]);
        assert!(step.is_notable());
        assert!(step
            .events
            .iter()
            .any(|event| matches!(event, AdapterEvent::AudioRouting { .. })));

        // A second identical chunk does not repeat the already recorded changes.
        let again = monitor.feed(changed.bytes(), 300);
        assert!(again.new_undocumented_changes.is_empty());
    }

    #[test]
    fn errors_render_readable_messages() {
        let error = BulkError::OpenFailed("path".to_string());
        assert!(error.to_string().contains("path"));
        let error = BulkError::WinUsbCall {
            call: "WinUsb_ReadPipe",
            detail: "boom".to_string(),
        };
        assert!(error.to_string().contains("WinUsb_ReadPipe"));
        let error = BulkError::EndpointMissing("no pipe".to_string());
        assert!(error.to_string().contains("no pipe"));
        let error = BulkError::ShortWrite {
            expected: 13,
            written: 4,
        };
        assert!(error.to_string().contains("13"));
        let error = BulkError::NotAvailable("unbound".to_string());
        assert!(error.to_string().contains("unbound"));
    }
}
