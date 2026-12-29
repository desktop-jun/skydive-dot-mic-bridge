//! Read-only DUML v1/v2 framing, passive push decoders and the single
//! allowlisted command builder.
//!
//! # Safety
//!
//! This module can **decode** arbitrary DUML frames and can **build** exactly
//! one command frame: [`build_get_version_v2`] (DUML v2 Get version, command
//! set `0x00`, command id `0x01`). There is intentionally no builder for clock
//! sync, setting writes, TX storage format, firmware updates or any other
//! command. Everything else in this module is passive decoding of frames the
//! receiver sends on its own.
//!
//! # Framing
//!
//! ```text
//! 0x55 | len | 0x04 | crc8 | payload ... | crc16 (LE)
//! ```
//!
//! * `crc8`: reflected polynomial `0x31` (reflected `0x8C`), init `0x77`, over
//!   the first three bytes, stored at offset 3.
//! * `crc16`: reflected polynomial `0x8408`. v2 frames validate with init
//!   `0x3692` to a residue of `0x0000` over the whole frame; v1 frames validate
//!   with init `0x0000` to a residue of `0xBB01` over the whole frame.

use std::fmt;

use smb_core::identity::{sanitize_serial, TxSlot};
use smb_core::mode::AudioRoutingStatus;
use smb_core::safety::{AllowedReadOnlyCommand, AllowlistedCommandFrame};

/// DUML start-of-frame byte.
pub const DUML_SYNC: u8 = 0x55;
/// DUML protocol version byte expected at offset 2.
pub const DUML_PROTOCOL_VERSION: u8 = 0x04;
/// Smallest valid frame length accepted by the parser (DUML v2 Get version
/// request is 13 bytes).
pub const MIN_FRAME_LEN: usize = 13;
/// Largest frame length accepted by the parser; the largest documented push
/// (v2 status with two TX) is 118 bytes.
pub const MAX_FRAME_LEN: usize = 256;

const CRC8_INIT: u8 = 0x77;
const CRC8_POLY_REFLECTED: u8 = 0x8C;
const CRC16_POLY_REFLECTED: u16 = 0x8408;
const CRC16_V1_INIT: u16 = 0x0000;
const CRC16_V1_RESIDUE: u16 = 0xBB01;
const CRC16_V2_INIT: u16 = 0x3692;

/// Header length of the v2 status push before the first TX slot.
pub const V2_STATUS_HEADER_LEN: usize = 52;
/// Size of one TX slot inside the v2 status push.
pub const V2_TX_SLOT_LEN: usize = 32;

/// Reflected CRC-8 used for the DUML header (poly `0x31` reflected to
/// `0x8C`, init `0x77`). Callers pass the first three frame bytes
/// (`0x55`, length, `0x04`).
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = CRC8_INIT;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if crc & 0x01 != 0 {
                crc = (crc >> 1) ^ CRC8_POLY_REFLECTED;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// Reflected CRC-16 (poly `0x8408`) with an explicit initial value.
pub fn crc16(data: &[u8], init: u16) -> u16 {
    let mut crc = init;
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            if crc & 0x01 != 0 {
                crc = (crc >> 1) ^ CRC16_POLY_REFLECTED;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// Validate a complete frame as DUML v2 (init `0x3692`, residue `0x0000`).
pub fn validate_v2_frame(frame: &[u8]) -> bool {
    frame.len() >= MIN_FRAME_LEN && crc16(frame, CRC16_V2_INIT) == 0
}

/// Validate a complete frame as DUML v1 (init `0x0000`, residue `0xBB01`).
pub fn validate_v1_frame(frame: &[u8]) -> bool {
    frame.len() >= MIN_FRAME_LEN && crc16(frame, CRC16_V1_INIT) == CRC16_V1_RESIDUE
}

/// DUML dialect marker at frame offset 11 of status pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DumlDialect {
    /// DUML v1 (marker `0x00`), used by the 2CA3:4011 mobile receiver
    /// heartbeat.
    V1,
    /// DUML v2 (marker `0x03`), used by the standard receivers' state pushes.
    V2,
}

/// A structurally valid, CRC-checked DUML frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumlFrame {
    bytes: Vec<u8>,
    dialect: Option<DumlDialect>,
}

impl DumlFrame {
    /// Validate `bytes` as a complete DUML frame and wrap it.
    ///
    /// Checks the sync byte, that the length byte matches the slice length,
    /// the protocol version `0x04`, the header CRC-8 and the trailing CRC-16
    /// (v2 residue `0x0000` or v1 residue `0xBB01`). Returns `None` otherwise.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < MIN_FRAME_LEN || bytes.len() > MAX_FRAME_LEN {
            return None;
        }
        if bytes[0] != DUML_SYNC
            || usize::from(bytes[1]) != bytes.len()
            || bytes[2] != DUML_PROTOCOL_VERSION
        {
            return None;
        }
        if crc8(&bytes[0..3]) != bytes[3] {
            return None;
        }
        if !validate_v2_frame(bytes) && !validate_v1_frame(bytes) {
            return None;
        }
        Some(Self {
            dialect: detect_dialect(bytes),
            bytes: bytes.to_vec(),
        })
    }

    /// Complete frame bytes including header and CRC.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Frame length in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Always `false`: a valid frame is never empty. Provided for lint
    /// compatibility with [`Self::len`].
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Frame-level command set byte (offset 9).
    pub fn cmd_set(&self) -> u8 {
        self.bytes[9]
    }

    /// Frame-level command id byte (offset 10).
    pub fn cmd_id(&self) -> u8 {
        self.bytes[10]
    }

    /// True when the ACK/response flag (bit `0x80` at offset 8) is set.
    pub fn is_ack(&self) -> bool {
        self.bytes[8] & 0x80 != 0
    }

    /// True when this is an unsolicited push (offset 8 is `0x00`).
    pub fn is_push(&self) -> bool {
        self.bytes[8] == 0x00
    }

    /// Detected dialect for heartbeat/status pushes (`0x00` = v1, `0x03` =
    /// v2 at offset 11); `None` for other frame types.
    pub fn dialect(&self) -> Option<DumlDialect> {
        self.dialect
    }
}

fn detect_dialect(bytes: &[u8]) -> Option<DumlDialect> {
    if bytes.len() < 12 {
        return None;
    }
    if bytes[8] == 0x00 && bytes[9] == 0x5b && bytes[10] == 0x03 {
        match bytes[11] {
            0x00 => Some(DumlDialect::V1),
            0x03 => Some(DumlDialect::V2),
            _ => None,
        }
    } else {
        None
    }
}

/// Incremental stream parser that extracts valid DUML frames from a byte
/// stream, resynchronising on garbage and dropping corrupted frames.
#[derive(Debug, Clone, Default)]
pub struct FrameParser {
    buffer: Vec<u8>,
    discarded_bytes: u64,
}

impl FrameParser {
    /// Create an empty stream parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append received bytes and return every complete valid frame now
    /// available, in order.
    pub fn push_bytes(&mut self, data: &[u8]) -> Vec<DumlFrame> {
        self.buffer.extend_from_slice(data);
        let mut frames = Vec::new();
        loop {
            match self.buffer.iter().position(|&byte| byte == DUML_SYNC) {
                None => {
                    self.discarded_bytes += self.buffer.len() as u64;
                    self.buffer.clear();
                    break;
                }
                Some(position) if position > 0 => {
                    self.discarded_bytes += position as u64;
                    self.buffer.drain(..position);
                }
                Some(_) => {}
            }
            if self.buffer.len() < 4 {
                break;
            }
            let len = usize::from(self.buffer[1]);
            if self.buffer[2] != DUML_PROTOCOL_VERSION
                || !(MIN_FRAME_LEN..=MAX_FRAME_LEN).contains(&len)
            {
                self.discarded_bytes += 1;
                self.buffer.remove(0);
                continue;
            }
            if self.buffer.len() < len {
                // Wait for the rest of the candidate frame.
                break;
            }
            let candidate = &self.buffer[..len];
            if let Some(frame) = DumlFrame::parse(candidate) {
                frames.push(frame);
                self.buffer.drain(..len);
            } else {
                // Bad header CRC or body CRC: skip one byte and resynchronise.
                self.discarded_bytes += 1;
                self.buffer.remove(0);
            }
        }
        frames
    }

    /// Number of bytes currently buffered for an incomplete frame.
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    /// Total bytes discarded while resynchronising or rejecting bad frames.
    pub fn discarded_bytes(&self) -> u64 {
        self.discarded_bytes
    }

    /// Drop any buffered partial frame.
    pub fn clear(&mut self) {
        self.buffer.clear();
    }
}

/// Four-component firmware version reported by devices and receivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FirmwareVersion {
    /// First component (shown leftmost).
    pub major: u8,
    /// Second component.
    pub minor: u8,
    /// Third component.
    pub patch: u8,
    /// Fourth component (shown rightmost).
    pub build: u8,
}

impl FirmwareVersion {
    /// Decode a v1 firmware field: bytes are already in display order
    /// (`01 01 00 38` → `1.1.0.56`).
    pub const fn from_v1_bytes(bytes: [u8; 4]) -> Self {
        Self {
            major: bytes[0],
            minor: bytes[1],
            patch: bytes[2],
            build: bytes[3],
        }
    }

    /// Decode a v2 firmware field: the four wire bytes are in reverse display
    /// order (`0a 00 01 03` → `3.1.0.10`).
    pub const fn from_v2_wire(bytes: [u8; 4]) -> Self {
        Self {
            major: bytes[3],
            minor: bytes[2],
            patch: bytes[1],
            build: bytes[0],
        }
    }
}

impl fmt::Display for FirmwareVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}.{}.{}",
            self.major, self.minor, self.patch, self.build
        )
    }
}

/// Decoded DUML v2 status push (`cmd_set 0x5b`, `cmd_id 0x03`, marker `0x03`,
/// length 54 / 86 / 118 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2StatusPush {
    /// Capability byte at frame offset 12 (varies with the number of TX).
    pub capability_byte: u8,
    /// Receiver flags byte 1 at frame offset 20.
    pub rx_flags_1: u8,
    /// Receiver flags byte 2 at frame offset 21.
    pub rx_flags_2: u8,
    /// Receiver gain dial in dB at frame offset 22.
    pub rx_gain_db: i8,
    /// Monitoring gain in dB at frame offset 27.
    pub monitoring_gain_db: i8,
    /// Connected TX bitmask at frame offset 44 (`0x01` = TX1, `0x02` = TX2).
    pub connected_tx_mask: u8,
    /// Receiver flags byte 3 at frame offset 48.
    pub rx_flags_3: u8,
    /// Zero or more 32-byte TX slots starting at offset 52.
    pub slots: Vec<V2TxSlot>,
}

impl V2StatusPush {
    /// Noise cancelling enabled receiver-level flag (`offset 20 & 0x20`, also
    /// reflected in the per-TX slot flags).
    pub const fn noise_cancelling_enabled(&self) -> bool {
        self.rx_flags_1 & 0x20 != 0
    }

    /// Strong (high) noise cancelling level flag (`offset 20 & 0x80`).
    pub const fn strong_noise_cancelling(&self) -> bool {
        self.rx_flags_1 & 0x80 != 0
    }

    /// Camera-active flag (`offset 20 & 0x08`).
    pub const fn camera_active(&self) -> bool {
        self.rx_flags_1 & 0x08 != 0
    }

    /// Stereo tracking enabled (`offset 21 & 0x04`).
    pub const fn stereo_tracking_enabled(&self) -> bool {
        self.rx_flags_2 & 0x04 != 0
    }

    /// Safety track enabled (`offset 48 & 0x40`).
    pub const fn safety_track_enabled(&self) -> bool {
        self.rx_flags_3 & 0x40 != 0
    }

    /// Clip limiter active (`offset 48 & 0x10`).
    pub const fn clip_limiter_active(&self) -> bool {
        self.rx_flags_3 & 0x10 != 0
    }

    /// Plug-free external speaker on (`offset 48 & 0x02`).
    pub const fn plug_free_speaker_on(&self) -> bool {
        self.rx_flags_3 & 0x02 != 0
    }

    /// Audio routing telemetry derived from the reported stereo / safety
    /// flags. This is the receiver's reported routing mode only, not proof of
    /// OS-level channel separation.
    pub const fn audio_routing_status(&self) -> AudioRoutingStatus {
        if self.stereo_tracking_enabled() {
            AudioRoutingStatus::StereoIndependent
        } else if self.safety_track_enabled() {
            AudioRoutingStatus::SafetyTrackMixed
        } else {
            AudioRoutingStatus::MonoMixed
        }
    }
}

/// One 32-byte transmitter slot inside a v2 status push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2TxSlot {
    /// Physical unit byte at slot offset 1 (`0x01` = TX1, `0x02` = TX2).
    pub unit: u8,
    /// Flags byte at slot offset 6 (LED off `0x02`, TX auto-off `0x10`,
    /// strong NC `0x20`, NC button permission `0x80`; bit `0x04` is read as
    /// mute by the reference decoder and is not in the protocol table).
    pub flags: u8,
    /// Battery flags at slot offset 7 (NC enabled `0x01`, charging `0x02`,
    /// battery gauge in bits `0x1C`; `0x20` is a constant set bit).
    pub battery_flags: u8,
    /// Clip limiter / audio flags at slot offset 8 (`0x04` clip limiter).
    pub clip_flags: u8,
    /// Audio flags at slot offset 9 (low cut `0x20`, voice tone `0x40`/`0x80`;
    /// bit `0x10` is read as recording by the reference decoder and is not in
    /// the protocol table).
    pub audio_flags: u8,
    /// Raw byte at slot offset 11 (constant `0x78` in samples).
    pub flag_byte_11: u8,
    /// Battery gauge value in bits `0x1C` of the battery flags (1..=7, larger
    /// appears to mean more depleted). `None` when the field is zero
    /// (unreachable per the protocol table).
    pub battery_gauge: Option<u8>,
    /// Charging flag (`battery_flags & 0x02`).
    pub charging: bool,
    /// Mute flag (`flags & 0x04`), as interpreted by the reference decoder.
    pub muted: bool,
    /// Recording flag (`audio_flags & 0x10`), as interpreted by the reference
    /// decoder; not documented in the protocol table.
    pub recording: bool,
    /// Low cut active (`audio_flags & 0x20`).
    pub low_cut: bool,
    /// Noise cancelling enabled for this TX (`battery_flags & 0x01`).
    pub noise_cancelling_enabled: bool,
    /// TX gain in dB at slot offset 13.
    pub gain_db: i8,
}

impl V2TxSlot {
    /// Transmitter slot for this unit byte, or `None` for an unknown unit.
    pub const fn tx_slot(&self) -> Option<TxSlot> {
        TxSlot::from_unit_byte(self.unit)
    }
}

/// Decode a v2 status push. Returns `None` when the frame is not a
/// well-formed v2 status push (wrong marker, wrong length or unexpected slot
/// header), which lets [`UnknownFrameTracker`] flag it for diagnostics.
pub fn decode_v2_status_push(frame: &DumlFrame) -> Option<V2StatusPush> {
    let bytes = frame.bytes();
    if bytes.len() < V2_STATUS_HEADER_LEN + 2
        || bytes[8] != 0x00
        || bytes[9] != 0x5b
        || bytes[10] != 0x03
        || bytes[11] != 0x03
    {
        return None;
    }
    let payload_len = bytes.len() - V2_STATUS_HEADER_LEN - 2;
    if !payload_len.is_multiple_of(V2_TX_SLOT_LEN) {
        return None;
    }
    let slot_count = payload_len / V2_TX_SLOT_LEN;
    if slot_count > 2 {
        return None;
    }
    let mut slots = Vec::with_capacity(slot_count);
    for chunk in bytes[V2_STATUS_HEADER_LEN..bytes.len() - 2]
        .as_chunks::<V2_TX_SLOT_LEN>()
        .0
    {
        if chunk[0] != 0x02 || chunk[5] != 0x1a {
            return None;
        }
        let flags = chunk[6];
        let battery_flags = chunk[7];
        let audio_flags = chunk[9];
        let raw_gauge = (battery_flags >> 2) & 0x07;
        slots.push(V2TxSlot {
            unit: chunk[1],
            flags,
            battery_flags,
            clip_flags: chunk[8],
            audio_flags,
            flag_byte_11: chunk[11],
            battery_gauge: if raw_gauge == 0 {
                None
            } else {
                Some(raw_gauge)
            },
            charging: battery_flags & 0x02 != 0,
            muted: flags & 0x04 != 0,
            recording: audio_flags & 0x10 != 0,
            low_cut: audio_flags & 0x20 != 0,
            noise_cancelling_enabled: battery_flags & 0x01 != 0,
            gain_db: chunk[13] as i8,
        });
    }
    Some(V2StatusPush {
        capability_byte: bytes[12],
        rx_flags_1: bytes[20],
        rx_flags_2: bytes[21],
        rx_gain_db: bytes[22] as i8,
        monitoring_gain_db: bytes[27] as i8,
        connected_tx_mask: bytes[44],
        rx_flags_3: bytes[48],
        slots,
    })
}

/// Bit mask of **documented** bits for one absolute byte offset of a v2 status
/// push.
///
/// Used by [`UnknownFrameTracker`] to report only changes in bits whose
/// meaning is not documented (for example undocumented TX slot flags that may
/// carry button events). Offsets before 12 are framing/sequence bytes and are
/// never compared.
pub fn documented_status_bits(offset: usize, frame_len: usize) -> u8 {
    match offset {
        12..=14 => 0xFF, // capability byte + record length
        20 => 0xAD,      // 0x01 environment, 0x04 lossless, 0x08 camera, 0x20 NC, 0x80 strong NC
        21 => 0x05,      // 0x01 auto-off, 0x04 stereo tracking
        22 | 27 => 0xFF, // RX gain dial, monitoring gain
        44 => 0x03,      // connected TX bitmask (TX1 / TX2)
        48 => 0x52,      // 0x02 plug-free, 0x10 clip limiter, 0x40 safety track
        off if off >= V2_STATUS_HEADER_LEN && off < frame_len.saturating_sub(2) => {
            match (off - V2_STATUS_HEADER_LEN) % V2_TX_SLOT_LEN {
                6 => 0xB2, // LED off 0x02, TX auto-off 0x10, strong NC 0x20, NC button permission 0x80
                7 => 0x1F, // NC enabled 0x01, charging 0x02, battery gauge 0x1C
                8 => 0x04, // clip limiter mirror
                9 => 0xE0, // low cut 0x20, voice tone 0x40/0x80
                _ => 0x00,
            }
        }
        _ => 0x00,
    }
}

#[derive(Debug, Clone, Copy)]
struct V2Record<'a> {
    tag: u8,
    unit: u8,
    data: &'a [u8],
}

fn parse_v2_records(bytes: &[u8]) -> Option<Vec<V2Record<'_>>> {
    if bytes.len() < 16
        || bytes[8] != 0x00
        || bytes[9] != 0x5b
        || bytes[10] != 0x03
        || bytes[11] != 0x03
    {
        return None;
    }
    let record_len = usize::from(u16::from_le_bytes([bytes[12], bytes[13]]));
    let end = 14usize.checked_add(record_len)?;
    if end != bytes.len() - 2 {
        return None;
    }
    let mut records = Vec::new();
    let mut position = 14usize;
    while position < end {
        if position + 6 > end {
            return None;
        }
        let len = usize::from(bytes[position + 5]);
        let data_start = position + 6;
        let data_end = data_start.checked_add(len)?;
        if data_end > end {
            return None;
        }
        records.push(V2Record {
            tag: bytes[position],
            unit: bytes[position + 1],
            data: &bytes[data_start..data_end],
        });
        position = data_end;
    }
    Some(records)
}

/// Firmware, identifier and product-name records for one unit inside a v2
/// identity push (unit `0` = receiver, `1` = TX1, `2` = TX2, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitIdentity {
    /// Raw unit index byte (0 = RX, 1 = TX1, 2 = TX2).
    pub unit_index: u8,
    /// 14-byte ASCII hardware serial from record tag `0x01`.
    pub serial: Option<String>,
    /// Firmware version from record tag `0x01`.
    pub firmware: Option<FirmwareVersion>,
    /// 6-character hex-like identifier from record tag `0x04`. Recorded for
    /// diagnostics only; never used as a stable identity.
    pub hex_id: Option<String>,
    /// Product name from record tag `0x06`.
    pub product_name: Option<String>,
}

impl UnitIdentity {
    fn new(unit_index: u8) -> Self {
        Self {
            unit_index,
            serial: None,
            firmware: None,
            hex_id: None,
            product_name: None,
        }
    }

    /// True for the receiver unit (unit index 0).
    pub const fn is_receiver(&self) -> bool {
        self.unit_index == 0
    }

    /// Transmitter slot for unit index 1 or 2, `None` for the receiver or an
    /// unknown unit index.
    pub const fn tx_slot(&self) -> Option<TxSlot> {
        match self.unit_index {
            1 => Some(TxSlot::Tx1),
            2 => Some(TxSlot::Tx2),
            _ => None,
        }
    }
}

/// Decoded v2 identity push with a record per reported unit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IdentityPush {
    /// Units in order of first appearance.
    pub units: Vec<UnitIdentity>,
}

fn decode_ascii_trimmed(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    let slice = &bytes[..end];
    if slice.is_empty() || !slice.iter().all(|&byte| (0x20..=0x7E).contains(&byte)) {
        return None;
    }
    std::str::from_utf8(slice).ok().map(str::to_string)
}

/// Decode a v2 identity push. Returns `None` when the frame is not a
/// well-formed record stream or contains no recognised unit record.
pub fn decode_v2_identity_push(frame: &DumlFrame) -> Option<IdentityPush> {
    let records = parse_v2_records(frame.bytes())?;
    let mut push = IdentityPush::default();
    for record in records {
        if !matches!(record.tag, 0x01 | 0x04 | 0x06) {
            continue;
        }
        let index = match push
            .units
            .iter()
            .position(|unit| unit.unit_index == record.unit)
        {
            Some(index) => index,
            None => {
                push.units.push(UnitIdentity::new(record.unit));
                push.units.len() - 1
            }
        };
        let unit = &mut push.units[index];
        match record.tag {
            0x01 => {
                if record.data.len() >= 18 {
                    unit.firmware = Some(FirmwareVersion::from_v2_wire([
                        record.data[0],
                        record.data[1],
                        record.data[2],
                        record.data[3],
                    ]));
                    unit.serial = std::str::from_utf8(&record.data[4..18])
                        .ok()
                        .and_then(sanitize_serial);
                }
            }
            0x04 => {
                unit.hex_id = decode_ascii_trimmed(record.data);
            }
            0x06 => {
                unit.product_name = decode_ascii_trimmed(record.data);
            }
            _ => {}
        }
    }
    if push.units.is_empty() {
        None
    } else {
        Some(push)
    }
}

/// One input level record from a v2 level push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxLevel {
    /// Raw unit index (1 = TX1, 2 = TX2).
    pub unit_index: u8,
    /// Audio input level (0..=255, scale unconfirmed).
    pub level: u8,
}

impl TxLevel {
    /// Transmitter slot for this unit index.
    pub const fn tx_slot(&self) -> Option<TxSlot> {
        match self.unit_index {
            1 => Some(TxSlot::Tx1),
            2 => Some(TxSlot::Tx2),
            _ => None,
        }
    }
}

/// Decoded v2 level push (`tag 0x05` records).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LevelPush {
    /// Level records in frame order.
    pub levels: Vec<TxLevel>,
}

/// Decode a v2 level push. Returns `None` when the frame is malformed or has
/// no level record.
pub fn decode_v2_level_push(frame: &DumlFrame) -> Option<LevelPush> {
    let records = parse_v2_records(frame.bytes())?;
    let mut push = LevelPush::default();
    for record in records {
        if record.tag == 0x05 && !record.data.is_empty() {
            push.levels.push(TxLevel {
                unit_index: record.unit,
                level: record.data[0],
            });
        }
    }
    if push.levels.is_empty() {
        None
    } else {
        Some(push)
    }
}

/// One transmitter slot of a v1 heartbeat (2CA3:4011 mobile receiver).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V1TxSlot {
    /// Slot number (slot 0 = TX1, slot 1 = TX2).
    pub slot: TxSlot,
    /// Whether the receiver reports a powered-on transmitter in this slot.
    pub present: bool,
    /// State byte (`0x20` strong NC, `0x04` low cut active).
    pub state: u8,
    /// TX flags byte (`0x20` present, `0x40` absent, `0x01` NC enabled).
    pub flags: u8,
    /// Audio input level (present TX only).
    pub audio_level: Option<u8>,
    /// Firmware version (present TX only).
    pub firmware: Option<FirmwareVersion>,
    /// 14-byte ASCII transmitter serial (present TX only).
    pub serial: Option<String>,
}

impl V1TxSlot {
    /// Noise cancelling enabled (`flags & 0x01`).
    pub const fn noise_cancelling_enabled(&self) -> bool {
        self.flags & 0x01 != 0
    }

    /// Strong noise cancelling mode (`state & 0x20`).
    pub const fn strong_noise_cancelling(&self) -> bool {
        self.state & 0x20 != 0
    }

    /// Low cut active (`state & 0x04`).
    pub const fn low_cut_active(&self) -> bool {
        self.state & 0x04 != 0
    }
}

/// Receiver entry of a v1 heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V1RxState {
    /// RX flags byte 0.
    pub flags0: u8,
    /// RX flags byte 1.
    pub flags1: u8,
    /// Receiver firmware version.
    pub firmware: FirmwareVersion,
    /// 14-byte ASCII receiver serial.
    pub serial: Option<String>,
    /// Plug-free external speaker on.
    pub plug_free_speaker_on: bool,
}

impl V1RxState {
    /// Camera-active power-on flag (`flags0 & 0x01`).
    pub const fn camera_active_power_on(&self) -> bool {
        self.flags0 & 0x01 != 0
    }

    /// Auto power-off flag (`flags0 & 0x02`).
    pub const fn auto_power_off(&self) -> bool {
        self.flags0 & 0x02 != 0
    }

    /// Stereo tracking active (`flags0 & 0x08`).
    pub const fn stereo_tracking_active(&self) -> bool {
        self.flags0 & 0x08 != 0
    }

    /// Safety track active (`flags1 & 0x80`).
    pub const fn safety_track_active(&self) -> bool {
        self.flags1 & 0x80 != 0
    }

    /// Clip limiter active (`flags1 & 0x20`).
    pub const fn clip_limiter_active(&self) -> bool {
        self.flags1 & 0x20 != 0
    }

    /// Audio routing telemetry derived from the reported stereo / safety
    /// flags (same semantics as the v2 status push).
    pub const fn audio_routing_status(&self) -> AudioRoutingStatus {
        if self.stereo_tracking_active() {
            AudioRoutingStatus::StereoIndependent
        } else if self.safety_track_active() {
            AudioRoutingStatus::SafetyTrackMixed
        } else {
            AudioRoutingStatus::MonoMixed
        }
    }
}

/// Decoded v1 heartbeat push (length 56 / 70 / 84 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V1Heartbeat {
    /// Device sub-state byte at offset 12.
    pub device_sub_state: u8,
    /// TX1 and TX2 slots in order.
    pub tx: [V1TxSlot; 2],
    /// Receiver entry.
    pub rx: V1RxState,
}

/// Decode a v1 heartbeat. Returns `None` for any malformed or unexpected
/// layout.
pub fn decode_v1_heartbeat(frame: &DumlFrame) -> Option<V1Heartbeat> {
    let bytes = frame.bytes();
    if bytes.len() < 16
        || bytes[8] != 0x00
        || bytes[9] != 0x5b
        || bytes[10] != 0x03
        || bytes[11] != 0x00
    {
        return None;
    }
    let end = bytes.len() - 2;
    let mut position = 14usize;
    let mut tx_slots = Vec::with_capacity(2);
    for slot in [TxSlot::Tx1, TxSlot::Tx2] {
        if position + 2 > end {
            return None;
        }
        let state = bytes[position];
        let flags = bytes[position + 1];
        if flags & 0x20 != 0 {
            if position + 23 > end {
                return None;
            }
            let entry = &bytes[position..position + 23];
            tx_slots.push(V1TxSlot {
                slot,
                present: true,
                state,
                flags,
                audio_level: Some(entry[2]),
                firmware: Some(FirmwareVersion::from_v1_bytes([
                    entry[4], entry[5], entry[6], entry[7],
                ])),
                serial: std::str::from_utf8(&entry[9..23])
                    .ok()
                    .and_then(sanitize_serial),
            });
            position += 23;
        } else if flags & 0x40 != 0 {
            tx_slots.push(V1TxSlot {
                slot,
                present: false,
                state,
                flags,
                audio_level: None,
                firmware: None,
                serial: None,
            });
            position += 9;
        } else {
            return None;
        }
    }
    if position + 22 != end {
        return None;
    }
    let rx_entry = &bytes[position..position + 22];
    let rx = V1RxState {
        flags0: rx_entry[0],
        flags1: rx_entry[1],
        firmware: FirmwareVersion::from_v1_bytes([
            rx_entry[2],
            rx_entry[3],
            rx_entry[4],
            rx_entry[5],
        ]),
        serial: std::str::from_utf8(&rx_entry[7..21])
            .ok()
            .and_then(sanitize_serial),
        plug_free_speaker_on: rx_entry[21] == 0x01,
    };
    let tx: [V1TxSlot; 2] = tx_slots.try_into().ok()?;
    Some(V1Heartbeat {
        device_sub_state: bytes[12],
        tx,
        rx,
    })
}

/// Parsed DUML v2 Get version response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionResponse {
    /// ASCII hardware name from the response (offset 13, 16 bytes, NUL
    /// padded), for example `DM203_RX` or `DM303_RX`.
    pub hardware_name: String,
    /// Firmware version from offsets 33..37 (wire order reversed).
    pub firmware: FirmwareVersion,
}

impl VersionResponse {
    /// Receiver model classified from the hardware name.
    pub fn model(&self) -> ReceiverModel {
        classify_receiver_model(Some(&self.hardware_name), None)
    }
}

/// Receiver hardware model identified from Get version / product name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReceiverModel {
    /// DJI Mic Mini 2S receiver (`DM203_RX`, or product name containing
    /// "Mini 2S").
    MicMini2S,
    /// DJI Mic 3 receiver (`DM303_RX`).
    Mic3,
    /// Not identified.
    Unknown,
}

impl ReceiverModel {
    /// Stable short label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::MicMini2S => "DJI Mic Mini 2S",
            Self::Mic3 => "DJI Mic 3",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ReceiverModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Classify the receiver model from the Get version hardware name and/or the
/// product-name record. Only documented markers are recognised; anything else
/// is [`ReceiverModel::Unknown`].
pub fn classify_receiver_model(
    hardware_name: Option<&str>,
    product_name: Option<&str>,
) -> ReceiverModel {
    if let Some(name) = hardware_name {
        let trimmed = name.trim();
        if trimmed.eq_ignore_ascii_case("DM303_RX") {
            return ReceiverModel::Mic3;
        }
        if trimmed.eq_ignore_ascii_case("DM203_RX") {
            return ReceiverModel::MicMini2S;
        }
    }
    if let Some(name) = product_name {
        if name.to_ascii_lowercase().contains("mini 2s") {
            return ReceiverModel::MicMini2S;
        }
    }
    ReceiverModel::Unknown
}

/// Parse a DUML v2 Get version response frame.
///
/// Layout (43 bytes in observed firmware): ACK flag at offset 8, command set
/// `0x00` / command id `0x01` at offsets 9–10; hardware name at offsets
/// 13..29 (16 bytes, NUL padded); four unidentified bytes at 29..33; firmware
/// at offsets 33..37 in reversed wire order.
pub fn parse_version_response(frame: &DumlFrame) -> Option<VersionResponse> {
    let bytes = frame.bytes();
    if bytes.len() < 37 || bytes[8] != 0x80 || bytes[9] != 0x00 || bytes[10] != 0x01 {
        return None;
    }
    let hardware_name = decode_ascii_trimmed(&bytes[13..29])?;
    let firmware = FirmwareVersion::from_v2_wire([bytes[33], bytes[34], bytes[35], bytes[36]]);
    Some(VersionResponse {
        hardware_name,
        firmware,
    })
}

/// A decoded, recognised incoming message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedMessage {
    /// v1 heartbeat (2CA3:4011 mobile receiver).
    V1Heartbeat(V1Heartbeat),
    /// v2 status push (`0x5b/0x03`, marker `0x03`, length 54/86/118).
    V2Status(V2StatusPush),
    /// v2 identity push (tag `0x01` / `0x04` / `0x06` records).
    V2Identity(IdentityPush),
    /// v2 level push (tag `0x05` records).
    V2Level(LevelPush),
    /// v2 keepalive (`0x5b/0x04`, 14 bytes).
    V2KeepAlive,
    /// Get version response (`0x00/0x01`, ACK flag set).
    VersionResponse(VersionResponse),
}

/// Decode an incoming frame into a recognised message. Returns `None` for any
/// frame the decoder does not know (which is not an error; the unknown frame
/// tracker records it for diagnostics).
pub fn decode_incoming(frame: &DumlFrame) -> Option<DecodedMessage> {
    let bytes = frame.bytes();
    if bytes.len() < 12 {
        return None;
    }
    match (bytes[9], bytes[10]) {
        (0x5b, 0x03) if bytes[8] == 0x00 => match bytes[11] {
            0x00 => decode_v1_heartbeat(frame).map(DecodedMessage::V1Heartbeat),
            0x03 => {
                if let Some(status) = decode_v2_status_push(frame) {
                    Some(DecodedMessage::V2Status(status))
                } else if let Some(identity) = decode_v2_identity_push(frame) {
                    Some(DecodedMessage::V2Identity(identity))
                } else {
                    decode_v2_level_push(frame).map(DecodedMessage::V2Level)
                }
            }
            _ => None,
        },
        (0x5b, 0x04) if bytes.len() == 14 => Some(DecodedMessage::V2KeepAlive),
        (0x00, 0x01) if bytes[8] & 0x80 != 0 => {
            parse_version_response(frame).map(DecodedMessage::VersionResponse)
        }
        _ => None,
    }
}

/// Build the **only** command frame this workspace can transmit: a DUML v2
/// Get version request (`cmd_set 0x00`, `cmd_id 0x01`) with the given
/// sequence number.
///
/// The 13-byte frame is:
///
/// ```text
/// 55 0d 04 <crc8> 02 5a <seq LE> 40 00 01 <crc16 LE>
/// ```
///
/// The result is an [`AllowlistedCommandFrame`], the only type receiver
/// adapters accept for transmission.
pub fn build_get_version_v2(seq: u16) -> AllowlistedCommandFrame {
    let mut bytes = vec![
        DUML_SYNC,
        0x0d,
        DUML_PROTOCOL_VERSION,
        0x00,
        0x02,
        0x5a,
        0x00,
        0x00,
        0x40,
        0x00,
        0x01,
        0x00,
        0x00,
    ];
    bytes[6..8].copy_from_slice(&seq.to_le_bytes());
    bytes[3] = crc8(&bytes[0..3]);
    let crc = crc16(&bytes[0..11], CRC16_V2_INIT);
    bytes[11..13].copy_from_slice(&crc.to_le_bytes());
    AllowlistedCommandFrame::new(AllowedReadOnlyCommand::DumlV2GetVersion, 0x00, 0x01, bytes)
        .expect("DUML v2 Get version is on the read-only allowlist")
}

/// One unknown frame recorded by [`UnknownFrameTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownFrameRecord {
    /// Caller-supplied timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Frame length in bytes.
    pub len: usize,
    /// Frame-level command set byte.
    pub cmd_set: u8,
    /// Frame-level command id byte.
    pub cmd_id: u8,
    /// Lower-case space-separated hex of the complete frame.
    pub hex: String,
}

/// One change of undocumented bits inside a known v2 status push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndocumentedChange {
    /// Caller-supplied timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Absolute byte offset inside the frame.
    pub offset: usize,
    /// Byte value in the previous status push.
    pub before: u8,
    /// Byte value in the new status push.
    pub after: u8,
    /// All bits that changed (`before ^ after`).
    pub changed_bits: u8,
    /// Changed bits that are not explained by the documented layout.
    pub undocumented_bits: u8,
}

const MAX_TRACKER_RECORDS: usize = 512;

/// Diagnostics helper for finding undocumented frames and undocumented
/// byte/bit changes inside known v2 status pushes — for example state bits
/// that may carry lower-button events.
///
/// * Frames that [`decode_incoming`] does not recognise are stored as
///   [`UnknownFrameRecord`] with their timestamp and hex.
/// * Consecutive v2 status pushes of the same length are diffed byte by byte
///   from offset 12; changed bits that are not covered by
///   [`documented_status_bits`] are stored as [`UndocumentedChange`].
/// * A status push with a different length (for example a TX connecting or
///   disconnecting) only resets the diff baseline.
///
/// Records are capped at 512 entries per list; further entries are counted in
/// `dropped_*`.
#[derive(Debug, Clone, Default)]
pub struct UnknownFrameTracker {
    known_count: u64,
    unknown_count: u64,
    unknown_frames: Vec<UnknownFrameRecord>,
    undocumented_changes: Vec<UndocumentedChange>,
    dropped_unknown: u64,
    dropped_changes: u64,
    last_status: Option<Vec<u8>>,
}

impl UnknownFrameTracker {
    /// Create an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Observe one decoded frame at `timestamp_ms`.
    pub fn observe(&mut self, frame: &DumlFrame, timestamp_ms: u64) {
        match decode_incoming(frame) {
            Some(DecodedMessage::V2Status(_)) => {
                self.known_count += 1;
                let bytes = frame.bytes();
                if let Some(previous) = &self.last_status {
                    if previous.len() == bytes.len() {
                        // The final two bytes are the CRC16 and change with any
                        // edit; they are not part of the payload comparison.
                        let payload_end = bytes.len().saturating_sub(2);
                        for offset in 12..payload_end {
                            let before = previous[offset];
                            let after = bytes[offset];
                            let changed = before ^ after;
                            if changed == 0 {
                                continue;
                            }
                            let documented = documented_status_bits(offset, bytes.len());
                            let undocumented_bits = changed & !documented;
                            if undocumented_bits != 0 {
                                if self.undocumented_changes.len() < MAX_TRACKER_RECORDS {
                                    self.undocumented_changes.push(UndocumentedChange {
                                        timestamp_ms,
                                        offset,
                                        before,
                                        after,
                                        changed_bits: changed,
                                        undocumented_bits,
                                    });
                                } else {
                                    self.dropped_changes += 1;
                                }
                            }
                        }
                    }
                }
                self.last_status = Some(bytes.to_vec());
            }
            Some(_) => {
                self.known_count += 1;
            }
            None => {
                self.unknown_count += 1;
                let bytes = frame.bytes();
                if self.unknown_frames.len() < MAX_TRACKER_RECORDS {
                    self.unknown_frames.push(UnknownFrameRecord {
                        timestamp_ms,
                        len: bytes.len(),
                        cmd_set: bytes[9],
                        cmd_id: bytes[10],
                        hex: format_hex(bytes),
                    });
                } else {
                    self.dropped_unknown += 1;
                }
            }
        }
    }

    /// Number of frames recognised by [`decode_incoming`].
    pub fn known_frame_count(&self) -> u64 {
        self.known_count
    }

    /// Number of frames not recognised by [`decode_incoming`].
    pub fn unknown_frame_count(&self) -> u64 {
        self.unknown_count
    }

    /// Recorded unknown frames, oldest first (capped at 512).
    pub fn unknown_frames(&self) -> &[UnknownFrameRecord] {
        &self.unknown_frames
    }

    /// Recorded undocumented bit changes, oldest first (capped at 512).
    pub fn undocumented_changes(&self) -> &[UndocumentedChange] {
        &self.undocumented_changes
    }

    /// Unknown frame records dropped after the cap was reached.
    pub fn dropped_unknown(&self) -> u64 {
        self.dropped_unknown
    }

    /// Undocumented change records dropped after the cap was reached.
    pub fn dropped_changes(&self) -> u64 {
        self.dropped_changes
    }

    /// Drop the status-push diff baseline (for example after reconnect) so the
    /// next push is not compared against a stale frame.
    pub fn reset_status_baseline(&mut self) {
        self.last_status = None;
    }
}

fn format_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS_2TX: &str = "55 76 04 A6 5A 02 00 00 00 5B 03 03 66 00 03 00 00 00 00 20 28 35 F4 00 00 00 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 03 00 00 00 52 00 00 00 02 01 00 00 00 1A 84 2B 04 30 00 78 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 02 02 00 00 00 1A 00 34 00 01 00 78 00 FA 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 08 47";
    const STATUS_1TX: &str = "55 56 04 67 5A 02 00 01 00 5B 03 03 46 00 03 00 00 00 00 20 28 31 00 00 00 00 00 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 02 00 00 00 10 00 00 00 02 02 00 00 00 1A 00 34 00 01 00 78 00 FA 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 C7 1D";
    const STATUS_0TX: &str = "55 36 04 3D 5A 02 00 02 00 5B 03 03 26 00 03 00 00 00 00 20 28 31 00 00 00 00 00 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 10 00 00 00 0B 4E";
    const IDENTITY: &str = "55 B8 04 CE 5A 02 00 03 00 5B 03 03 A8 00 01 00 00 00 00 12 01 00 00 02 52 58 30 30 30 30 30 30 30 30 30 30 30 31 04 00 00 00 00 06 41 31 42 32 43 33 06 00 00 00 00 0C 44 4A 49 20 4D 69 63 20 4D 69 6E 69 01 01 00 00 00 12 0A 00 01 03 54 58 31 30 30 30 30 30 30 30 30 30 30 31 04 01 00 00 00 06 44 34 45 35 46 36 06 01 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 01 02 00 00 00 12 0B 00 02 04 54 58 32 30 30 30 30 30 30 30 30 30 30 31 04 02 00 00 00 06 41 37 42 38 43 39 06 02 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 22 19";
    const LEVEL: &str =
        "55 1E 04 8A 5A 02 00 04 00 5B 03 03 0E 00 05 01 00 00 00 01 30 05 02 00 00 00 01 10 40 B6";
    const KEEPALIVE: &str = "55 0E 04 66 5A 02 00 05 00 5B 04 03 8F A7";
    const V1_HB_2TX: &str = "55 54 04 F6 5A 02 0E 79 00 5B 03 00 47 00 B0 25 38 00 01 01 00 38 0E 42 42 42 42 42 42 42 42 42 42 42 42 42 42 A4 25 20 00 01 01 00 38 0E 43 43 43 43 43 43 43 43 43 43 43 43 43 43 32 20 01 02 00 38 0E 41 41 41 41 41 41 41 41 41 41 41 41 41 41 00 97 4E";
    const V1_HB_1TX: &str = "55 46 04 8B 5A 02 0F 79 00 5B 03 00 47 00 B0 25 38 00 01 01 00 38 0E 42 42 42 42 42 42 42 42 42 42 42 42 42 42 00 40 00 00 00 00 00 00 00 32 20 01 02 00 38 0E 41 41 41 41 41 41 41 41 41 41 41 41 41 41 00 55 C6";
    const V1_HB_0TX: &str = "55 38 04 E1 5A 02 10 79 00 5B 03 00 47 00 00 40 00 00 00 00 00 00 00 00 40 00 00 00 00 00 00 00 32 20 01 02 00 38 0E 41 41 41 41 41 41 41 41 41 41 41 41 41 41 00 7C B2";
    const VERRESP_DM303: &str = "55 2B 04 58 5A 02 00 01 80 00 01 00 01 44 4D 33 30 33 5F 52 58 00 00 00 00 00 00 00 00 10 05 19 63 0A 00 01 03 01 00 00 00 5E 45";
    const VERRESP_DM203: &str = "55 2B 04 58 5A 02 00 01 80 00 01 00 01 44 4D 32 30 33 5F 52 58 00 00 00 00 00 00 00 00 10 05 19 63 0A 00 01 03 01 00 00 00 0E 88";

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|token| u8::from_str_radix(token, 16).expect("valid hex fixture"))
            .collect()
    }

    fn frame(hex: &str) -> DumlFrame {
        let bytes = hex_to_bytes(hex);
        DumlFrame::parse(&bytes).expect("fixture is a valid frame")
    }

    /// Build a valid frame from a template (without CRC or with old CRC) after
    /// applying byte edits, recomputing the trailing CRC-16. Test helper for
    /// incoming push fixtures only.
    fn edited_frame(template_hex: &str, edits: &[(usize, u8)]) -> DumlFrame {
        let mut bytes = hex_to_bytes(template_hex);
        for &(offset, value) in edits {
            bytes[offset] = value;
        }
        let body_len = bytes.len() - 2;
        let crc = crc16(&bytes[..body_len], CRC16_V2_INIT);
        bytes[body_len..].copy_from_slice(&crc.to_le_bytes());
        DumlFrame::parse(&bytes).expect("edited fixture is a valid frame")
    }

    #[test]
    fn crc8_matches_verified_frames() {
        assert_eq!(crc8(&[0x55, 0x0d, 0x04]), 0x33);
        assert_eq!(crc8(&[0x55, 0x16, 0x04]), 0xFC);
        assert_eq!(crc8(&[0x55, 0x13, 0x04]), 0x03);
        assert_eq!(crc8(&[0x55, 0x2b, 0x04]), 0x58);
    }

    #[test]
    fn crc16_rule_matches_v1_and_v2_frames() {
        let getver = hex_to_bytes("55 0d 04 33 02 5a 00 01 40 00 01 72 91");
        assert!(validate_v2_frame(&getver));
        assert_eq!(crc16(&getver, CRC16_V2_INIT), 0);
        let v2cmd =
            hex_to_bytes("55 16 04 fc 02 5a 40 b6 40 5b 01 02 ff ff 00 00 37 00 01 00 dd e2");
        assert!(validate_v2_frame(&v2cmd));
        let v1cmd = hex_to_bytes("55 13 04 03 02 5a 01 00 40 5b 01 00 03 1d 00 01 01 91 fb");
        assert!(validate_v1_frame(&v1cmd));
        assert_eq!(crc16(&v1cmd, CRC16_V1_INIT), CRC16_V1_RESIDUE);
        let verresp = hex_to_bytes(VERRESP_DM303);
        assert!(validate_v2_frame(&verresp));
    }

    #[test]
    fn parser_rejects_corrupted_and_short_frames() {
        let mut bytes = hex_to_bytes(STATUS_0TX);
        bytes[30] ^= 0x01; // corrupt payload without fixing CRC
        assert!(DumlFrame::parse(&bytes).is_none());
        let mut bytes = hex_to_bytes(STATUS_0TX);
        bytes[3] ^= 0x01; // corrupt header CRC-8
        assert!(DumlFrame::parse(&bytes).is_none());
        assert!(DumlFrame::parse(&bytes[..bytes.len() - 1]).is_none());
        assert!(DumlFrame::parse(&[]).is_none());
    }

    #[test]
    fn parser_reassembles_fragmented_stream_and_resynchronises() {
        let bytes = hex_to_bytes(STATUS_0TX);
        let mut parser = FrameParser::new();
        for (index, &byte) in bytes.iter().enumerate() {
            let frames = parser.push_bytes(&[byte]);
            if index + 1 < bytes.len() {
                assert!(frames.is_empty());
            } else {
                assert_eq!(frames.len(), 1);
                assert_eq!(frames[0].bytes(), &bytes[..]);
            }
        }
        assert_eq!(parser.buffered_len(), 0);
        assert_eq!(parser.discarded_bytes(), 0);

        // Garbage prefix plus two concatenated frames in one read.
        let mut stream = vec![0x00, 0xAA, 0x55, 0x01];
        stream.extend_from_slice(&bytes);
        stream.extend_from_slice(&hex_to_bytes(STATUS_1TX));
        let mut parser = FrameParser::new();
        let frames = parser.push_bytes(&stream);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].bytes(), &bytes[..]);
        assert_eq!(frames[1].len(), 86);
        assert!(parser.discarded_bytes() >= 4);
        assert_eq!(parser.buffered_len(), 0);

        // A bad frame is dropped and the parser recovers on the next frame.
        let mut corrupted = bytes.clone();
        corrupted[2] = 0x03; // invalid protocol version -> not 0x55 resync issue
        let mut stream = corrupted;
        stream.extend_from_slice(&bytes);
        let mut parser = FrameParser::new();
        let frames = parser.push_bytes(&stream);
        assert_eq!(frames.len(), 1);
        assert!(parser.discarded_bytes() >= 1);
    }

    #[test]
    fn parser_keeps_partial_frame_buffered_and_can_clear() {
        let bytes = hex_to_bytes(LEVEL);
        let mut parser = FrameParser::new();
        assert!(parser.push_bytes(&bytes[..10]).is_empty());
        assert_eq!(parser.buffered_len(), 10);
        parser.clear();
        assert_eq!(parser.buffered_len(), 0);
        assert_eq!(parser.push_bytes(&bytes).len(), 1);
    }

    #[test]
    fn frame_accessors_and_dialect() {
        let status = frame(STATUS_0TX);
        assert_eq!(status.len(), 54);
        assert!(!status.is_empty());
        assert_eq!(status.cmd_set(), 0x5b);
        assert_eq!(status.cmd_id(), 0x03);
        assert!(status.is_push());
        assert!(!status.is_ack());
        assert_eq!(status.dialect(), Some(DumlDialect::V2));

        let v1 = frame(V1_HB_0TX);
        assert_eq!(v1.dialect(), Some(DumlDialect::V1));

        let ver = frame(VERRESP_DM303);
        assert!(ver.is_ack());
        assert!(!ver.is_push());
        assert_eq!(ver.dialect(), None);
        assert_eq!(ver.cmd_set(), 0x00);
        assert_eq!(ver.cmd_id(), 0x01);

        let getver = build_get_version_v2(0x0100);
        let parsed = DumlFrame::parse(getver.bytes()).expect("built frame is valid");
        assert_eq!(parsed.len(), 13);
        assert!(!parsed.is_ack());
        assert!(!parsed.is_push());
    }

    #[test]
    fn build_get_version_v2_matches_verified_sample_and_changes_with_seq() {
        let built = build_get_version_v2(0x0100);
        assert_eq!(
            built.bytes(),
            &hex_to_bytes("55 0d 04 33 02 5a 00 01 40 00 01 72 91")[..]
        );
        assert_eq!(built.command(), AllowedReadOnlyCommand::DumlV2GetVersion);
        assert_eq!(built.cmd_set(), 0x00);
        assert_eq!(built.cmd_id(), 0x01);
        assert!(validate_v2_frame(built.bytes()));
        assert!(!smb_core::safety::is_forbidden_command_id(0x00, 0x01));

        let other = build_get_version_v2(0x1234);
        assert_eq!(&other.bytes()[6..8], &[0x34, 0x12]);
        assert_ne!(other.bytes(), built.bytes());
        assert!(DumlFrame::parse(other.bytes()).is_some());
        // Header layout is identical: sync, length 13, version 4, attr, 0x5a, 0x40, cmd 0x00/0x01.
        assert_eq!(&other.bytes()[0..3], &[0x55, 0x0d, 0x04]);
        assert_eq!(&other.bytes()[4..6], &[0x02, 0x5a]);
        assert_eq!(&other.bytes()[8..11], &[0x40, 0x00, 0x01]);
    }

    #[test]
    fn decode_v2_status_push_two_tx() {
        let push = decode_v2_status_push(&frame(STATUS_2TX)).expect("valid status push");
        assert_eq!(push.capability_byte, 0x66);
        assert_eq!(push.rx_flags_1, 0x28);
        assert_eq!(push.rx_flags_2, 0x35);
        assert_eq!(push.rx_gain_db, -12);
        assert_eq!(push.monitoring_gain_db, 6);
        assert_eq!(push.connected_tx_mask, 0x03);
        assert_eq!(push.rx_flags_3, 0x52);
        assert!(push.noise_cancelling_enabled());
        assert!(!push.strong_noise_cancelling());
        assert!(push.camera_active());
        assert!(push.stereo_tracking_enabled());
        assert!(push.safety_track_enabled());
        assert!(push.clip_limiter_active());
        assert!(push.plug_free_speaker_on());
        assert_eq!(
            push.audio_routing_status(),
            AudioRoutingStatus::StereoIndependent
        );
        assert_eq!(push.slots.len(), 2);

        let tx1 = &push.slots[0];
        assert_eq!(tx1.unit, 0x01);
        assert_eq!(tx1.tx_slot(), Some(TxSlot::Tx1));
        assert!(tx1.muted);
        assert_eq!(tx1.battery_gauge, Some(2));
        assert!(tx1.charging);
        assert!(tx1.noise_cancelling_enabled);
        assert!(tx1.recording);
        assert!(tx1.low_cut);
        assert_eq!(tx1.gain_db, 6);

        let tx2 = &push.slots[1];
        assert_eq!(tx2.unit, 0x02);
        assert_eq!(tx2.tx_slot(), Some(TxSlot::Tx2));
        assert!(!tx2.muted);
        assert_eq!(tx2.battery_gauge, Some(5));
        assert!(!tx2.charging);
        assert!(!tx2.noise_cancelling_enabled);
        assert!(!tx2.recording);
        assert!(!tx2.low_cut);
        assert_eq!(tx2.gain_db, -6);
    }

    #[test]
    fn decode_v2_status_push_one_and_zero_tx_and_audio_routing() {
        let one = decode_v2_status_push(&frame(STATUS_1TX)).expect("1-TX status");
        assert_eq!(one.connected_tx_mask, 0x02);
        assert_eq!(one.slots.len(), 1);
        assert_eq!(one.slots[0].tx_slot(), Some(TxSlot::Tx2));
        assert_eq!(one.slots[0].battery_gauge, Some(5));
        assert!(!one.stereo_tracking_enabled());
        assert!(!one.safety_track_enabled());
        assert_eq!(one.audio_routing_status(), AudioRoutingStatus::MonoMixed);

        let zero = decode_v2_status_push(&frame(STATUS_0TX)).expect("0-TX status");
        assert_eq!(zero.connected_tx_mask, 0x00);
        assert!(zero.slots.is_empty());
        assert_eq!(zero.audio_routing_status(), AudioRoutingStatus::MonoMixed);

        // Safety track without stereo maps to SafetyTrackMixed.
        let safety =
            decode_v2_status_push(&edited_frame(STATUS_0TX, &[(48, 0x50)])).expect("edited status");
        assert!(safety.safety_track_enabled());
        assert!(!safety.stereo_tracking_enabled());
        assert_eq!(
            safety.audio_routing_status(),
            AudioRoutingStatus::SafetyTrackMixed
        );
        assert!(safety.clip_limiter_active());
    }

    #[test]
    fn status_decoder_rejects_wrong_shape() {
        assert!(decode_v2_status_push(&frame(IDENTITY)).is_none());
        assert!(decode_v2_status_push(&frame(LEVEL)).is_none());
        assert!(decode_v2_status_push(&frame(V1_HB_2TX)).is_none());
        // Wrong slot header tag in an otherwise status-sized frame.
        let bad = edited_frame(STATUS_1TX, &[(52, 0x03)]);
        assert!(decode_v2_status_push(&bad).is_none());
    }

    #[test]
    fn identity_push_decodes_all_units() {
        let push = decode_v2_identity_push(&frame(IDENTITY)).expect("valid identity push");
        assert_eq!(push.units.len(), 3);

        let rx = &push.units[0];
        assert_eq!(rx.unit_index, 0);
        assert!(rx.is_receiver());
        assert_eq!(rx.tx_slot(), None);
        assert_eq!(rx.serial.as_deref(), Some("RX000000000001"));
        assert_eq!(rx.firmware.unwrap().to_string(), "2.0.0.1");
        assert_eq!(rx.hex_id.as_deref(), Some("A1B2C3"));
        assert_eq!(rx.product_name.as_deref(), Some("DJI Mic Mini"));

        let tx1 = &push.units[1];
        assert_eq!(tx1.unit_index, 1);
        assert!(!tx1.is_receiver());
        assert_eq!(tx1.tx_slot(), Some(TxSlot::Tx1));
        assert_eq!(tx1.serial.as_deref(), Some("TX100000000001"));
        assert_eq!(tx1.firmware.unwrap().to_string(), "3.1.0.10");
        assert_eq!(tx1.hex_id.as_deref(), Some("D4E5F6"));
        assert_eq!(tx1.product_name.as_deref(), Some("DJI Mic Mini 2S"));

        let tx2 = &push.units[2];
        assert_eq!(tx2.unit_index, 2);
        assert_eq!(tx2.tx_slot(), Some(TxSlot::Tx2));
        assert_eq!(tx2.serial.as_deref(), Some("TX200000000001"));
        assert_eq!(tx2.firmware.unwrap().to_string(), "4.2.0.11");
    }

    #[test]
    fn identity_serial_with_bad_bytes_is_not_accepted() {
        let mut bytes = hex_to_bytes(IDENTITY);
        // Corrupt the first serial byte (offset 14 + 6 + 4 = 24) to a non-printable byte.
        let serial_offset = 14 + 6 + 4;
        for index in 0..14 {
            bytes[serial_offset + index] = 0x00;
        }
        let body_len = bytes.len() - 2;
        let crc = crc16(&bytes[..body_len], CRC16_V2_INIT);
        bytes[body_len..].copy_from_slice(&crc.to_le_bytes());
        let push = decode_v2_identity_push(&DumlFrame::parse(&bytes).unwrap()).unwrap();
        assert_eq!(push.units[0].serial, None);
        assert!(push.units[1].serial.is_some());
    }

    #[test]
    fn level_push_decodes_levels() {
        let push = decode_v2_level_push(&frame(LEVEL)).expect("valid level push");
        assert_eq!(push.levels.len(), 2);
        assert_eq!(push.levels[0].unit_index, 1);
        assert_eq!(push.levels[0].tx_slot(), Some(TxSlot::Tx1));
        assert_eq!(push.levels[0].level, 0x30);
        assert_eq!(push.levels[1].unit_index, 2);
        assert_eq!(push.levels[1].tx_slot(), Some(TxSlot::Tx2));
        assert_eq!(push.levels[1].level, 0x10);
    }

    #[test]
    fn decode_v1_heartbeat_variants() {
        let two = decode_v1_heartbeat(&frame(V1_HB_2TX)).expect("2-TX heartbeat");
        assert_eq!(two.device_sub_state, 0x47);
        assert!(two.tx[0].present);
        assert_eq!(two.tx[0].slot, TxSlot::Tx1);
        assert_eq!(two.tx[0].state, 0xb0);
        assert_eq!(two.tx[0].flags, 0x25);
        assert!(two.tx[0].noise_cancelling_enabled());
        assert!(two.tx[0].strong_noise_cancelling());
        assert!(!two.tx[0].low_cut_active());
        assert_eq!(two.tx[0].audio_level, Some(0x38));
        assert_eq!(two.tx[0].firmware.unwrap().to_string(), "1.1.0.56");
        assert_eq!(two.tx[0].serial.as_deref(), Some("BBBBBBBBBBBBBB"));
        assert!(two.tx[1].present);
        assert_eq!(two.tx[1].slot, TxSlot::Tx2);
        assert_eq!(two.tx[1].serial.as_deref(), Some("CCCCCCCCCCCCCC"));
        assert_eq!(two.rx.flags0, 0x32);
        assert_eq!(two.rx.flags1, 0x20);
        assert!(!two.rx.stereo_tracking_active());
        assert!(!two.rx.safety_track_active());
        assert!(two.rx.clip_limiter_active());
        assert!(two.rx.auto_power_off());
        assert!(!two.rx.camera_active_power_on());
        assert_eq!(two.rx.firmware.to_string(), "1.2.0.56");
        assert_eq!(two.rx.serial.as_deref(), Some("AAAAAAAAAAAAAA"));
        assert!(!two.rx.plug_free_speaker_on);
        assert_eq!(two.rx.audio_routing_status(), AudioRoutingStatus::MonoMixed);

        let one = decode_v1_heartbeat(&frame(V1_HB_1TX)).expect("1-TX heartbeat");
        assert!(one.tx[0].present);
        assert!(!one.tx[1].present);
        assert_eq!(one.tx[1].flags & 0x40, 0x40);
        assert!(one.tx[1].serial.is_none());

        let zero = decode_v1_heartbeat(&frame(V1_HB_0TX)).expect("0-TX heartbeat");
        assert!(!zero.tx[0].present);
        assert!(!zero.tx[1].present);
        assert_eq!(zero.rx.serial.as_deref(), Some("AAAAAAAAAAAAAA"));
    }

    #[test]
    fn v1_heartbeat_rx_flags_map_to_audio_routing() {
        // RX entry starts at offset 14 + 23 + 23 = 60 in the 2-TX heartbeat.
        let stereo =
            decode_v1_heartbeat(&edited_frame(V1_HB_2TX, &[(60, 0x3A)])).expect("edited heartbeat");
        assert!(stereo.rx.stereo_tracking_active());
        assert_eq!(
            stereo.rx.audio_routing_status(),
            AudioRoutingStatus::StereoIndependent
        );
        let safety =
            decode_v1_heartbeat(&edited_frame(V1_HB_2TX, &[(61, 0xA0)])).expect("edited heartbeat");
        assert!(safety.rx.safety_track_active());
        assert_eq!(
            safety.rx.audio_routing_status(),
            AudioRoutingStatus::SafetyTrackMixed
        );
    }

    #[test]
    fn decode_version_response_and_receiver_model() {
        let mic3 = parse_version_response(&frame(VERRESP_DM303)).expect("DM303 response");
        assert_eq!(mic3.hardware_name, "DM303_RX");
        assert_eq!(mic3.firmware.to_string(), "3.1.0.10");
        assert_eq!(mic3.model(), ReceiverModel::Mic3);

        let mini = parse_version_response(&frame(VERRESP_DM203)).expect("DM203 response");
        assert_eq!(mini.hardware_name, "DM203_RX");
        assert_eq!(mini.firmware.to_string(), "3.1.0.10");
        assert_eq!(mini.model(), ReceiverModel::MicMini2S);

        // Requests and other frames are not version responses.
        assert!(parse_version_response(&frame(STATUS_0TX)).is_none());
        assert!(parse_version_response(&frame("55 0d 04 33 02 5a 00 01 40 00 01 72 91")).is_none());
    }

    #[test]
    fn classify_receiver_model_is_documented_only() {
        assert_eq!(
            classify_receiver_model(Some("DM303_RX"), None),
            ReceiverModel::Mic3
        );
        assert_eq!(
            classify_receiver_model(Some("DM203_RX"), None),
            ReceiverModel::MicMini2S
        );
        assert_eq!(
            classify_receiver_model(None, Some("DJI Mic Mini 2S")),
            ReceiverModel::MicMini2S
        );
        assert_eq!(
            classify_receiver_model(Some("DM999_RX"), None),
            ReceiverModel::Unknown
        );
        assert_eq!(classify_receiver_model(None, None), ReceiverModel::Unknown);
        assert_eq!(
            classify_receiver_model(None, Some("DJI Mic Mini")),
            ReceiverModel::Unknown
        );
        assert_eq!(ReceiverModel::MicMini2S.to_string(), "DJI Mic Mini 2S");
    }

    #[test]
    fn decode_incoming_classifies_every_known_frame() {
        assert!(matches!(
            decode_incoming(&frame(STATUS_2TX)),
            Some(DecodedMessage::V2Status(_))
        ));
        assert!(matches!(
            decode_incoming(&frame(STATUS_1TX)),
            Some(DecodedMessage::V2Status(_))
        ));
        assert!(matches!(
            decode_incoming(&frame(STATUS_0TX)),
            Some(DecodedMessage::V2Status(_))
        ));
        assert!(matches!(
            decode_incoming(&frame(IDENTITY)),
            Some(DecodedMessage::V2Identity(_))
        ));
        assert!(matches!(
            decode_incoming(&frame(LEVEL)),
            Some(DecodedMessage::V2Level(_))
        ));
        assert_eq!(
            decode_incoming(&frame(KEEPALIVE)),
            Some(DecodedMessage::V2KeepAlive)
        );
        assert!(matches!(
            decode_incoming(&frame(V1_HB_2TX)),
            Some(DecodedMessage::V1Heartbeat(_))
        ));
        assert!(matches!(
            decode_incoming(&frame(V1_HB_1TX)),
            Some(DecodedMessage::V1Heartbeat(_))
        ));
        assert!(matches!(
            decode_incoming(&frame(V1_HB_0TX)),
            Some(DecodedMessage::V1Heartbeat(_))
        ));
        assert!(matches!(
            decode_incoming(&frame(VERRESP_DM303)),
            Some(DecodedMessage::VersionResponse(_))
        ));

        // A v2 status marker with no valid payload shape is unknown.
        let unknown = edited_frame("55 0e 04 66 5a 02 00 09 00 5b 05 03 01 00", &[]);
        assert!(decode_incoming(&unknown).is_none());
    }

    #[test]
    fn unknown_frame_tracker_records_unknown_frames_with_timestamp() {
        let mut tracker = UnknownFrameTracker::new();
        let unknown = edited_frame("55 0e 04 66 5a 02 00 09 00 5b 05 03 01 00", &[]);
        tracker.observe(&unknown, 1234);
        assert_eq!(tracker.known_frame_count(), 0);
        assert_eq!(tracker.unknown_frame_count(), 1);
        let records = tracker.unknown_frames();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].timestamp_ms, 1234);
        assert_eq!(records[0].len, 14);
        assert_eq!(records[0].cmd_set, 0x5b);
        assert_eq!(records[0].cmd_id, 0x05);
        assert!(records[0].hex.starts_with("55 0e 04"));
        assert!(records[0].hex.contains("5b 05"));

        // Known frames are counted but not stored as unknown.
        tracker.observe(&frame(STATUS_0TX), 1300);
        tracker.observe(&frame(KEEPALIVE), 1301);
        tracker.observe(&frame(VERRESP_DM303), 1302);
        tracker.observe(&frame(V1_HB_2TX), 1303);
        assert_eq!(tracker.unknown_frame_count(), 1);
        assert_eq!(tracker.known_frame_count(), 4);
        assert!(tracker.undocumented_changes().is_empty());
    }

    #[test]
    fn unknown_frame_tracker_detects_only_undocumented_status_changes() {
        let mut tracker = UnknownFrameTracker::new();
        tracker.observe(&frame(STATUS_2TX), 100);
        assert!(tracker.undocumented_changes().is_empty());

        // Documented changes only: NC bit (offset 20), gain (22), stereo flag (21),
        // connected mask unchanged, slot 6 documented bits, slot 9 low cut/voice tone.
        let documented = edited_frame(
            STATUS_2TX,
            &[
                (20, 0x08),     // 0x28 -> 0x08: documented 0x20 NC bit changed
                (21, 0x31),     // 0x35 -> 0x31: documented 0x04 stereo bit changed
                (22, 0x00),     // gain
                (27, 0x03),     // monitoring gain
                (48, 0x10),     // 0x52 -> 0x10: documented safety/clip/plug-free bits changed
                (58, 0x86), // slot1 flags 0x84 -> 0x86: documented 0x02 LED bit changed (0x04 mute unchanged)
                (58 + 1, 0x2B), // unchanged
                (58 + 3, 0x70), // slot1 audio flags 0x30 -> 0x70: documented 0x40 voice tone; 0x10 recording unchanged
            ],
        );
        tracker.observe(&documented, 200);
        assert!(
            tracker.undocumented_changes().is_empty(),
            "documented-only changes must not be reported: {:?}",
            tracker.undocumented_changes()
        );

        // Undocumented changes: header offset 45 (unknown), slot1 mute bit
        // (offset 52+6 = 58, bit 0x04) and slot1 recording bit (offset 61,
        // bit 0x10), slot gain byte (offset 52+13 = 65).
        let changed = edited_frame(
            STATUS_2TX,
            &[
                (20, 0x08),
                (21, 0x31),
                (22, 0x00),
                (27, 0x03),
                (48, 0x10),
                (45, 0x40),     // undocumented header byte 45
                (58, 0x82),     // 0x86 -> 0x82: undocumented 0x04 mute bit toggles
                (58 + 3, 0xA0), // 0x30 -> 0xA0: undocumented 0x10 recording bit toggles (voice tone 0x40 documented)
                (58 + 7, 0x07), // 0x06 -> 0x07: undocumented TX gain byte
            ],
        );
        tracker.observe(&changed, 300);
        let diffs = tracker.undocumented_changes();
        assert_eq!(diffs.len(), 4, "unexpected diffs: {diffs:?}");
        assert_eq!(
            (
                diffs[0].offset,
                diffs[0].before,
                diffs[0].after,
                diffs[0].undocumented_bits
            ),
            (45, 0x00, 0x40, 0x40)
        );
        assert_eq!((diffs[1].offset, diffs[1].undocumented_bits), (58, 0x04));
        assert_eq!(
            (diffs[2].offset, diffs[2].undocumented_bits),
            (58 + 3, 0x10)
        );
        assert_eq!(
            (diffs[3].offset, diffs[3].undocumented_bits),
            (58 + 7, 0x01)
        );
        assert!(diffs.iter().all(|diff| diff.timestamp_ms == 300));
        assert_eq!(diff_documented_mask(20, 118), 0xAD);
        assert_eq!(diff_documented_mask(61, 118), 0xE0);
        assert_eq!(diff_documented_mask(15, 118), 0x00);
    }

    fn diff_documented_mask(offset: usize, len: usize) -> u8 {
        documented_status_bits(offset, len)
    }

    #[test]
    fn unknown_frame_tracker_resets_baseline_when_status_shape_changes() {
        let mut tracker = UnknownFrameTracker::new();
        tracker.observe(&frame(STATUS_2TX), 100);
        // Different length (1-TX): baseline resets, no diff records.
        tracker.observe(&frame(STATUS_1TX), 200);
        assert!(tracker.undocumented_changes().is_empty());
        tracker.observe(&frame(STATUS_2TX), 300);
        assert!(tracker.undocumented_changes().is_empty());

        // Baseline can be dropped explicitly (for example after reconnect).
        tracker.reset_status_baseline();
        let changed = edited_frame(STATUS_2TX, &[(45, 0x80)]);
        tracker.observe(&changed, 400);
        assert!(tracker.undocumented_changes().is_empty());
    }
}
