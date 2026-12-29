//! Receiver adapter abstraction and an in-memory mock adapter.
//!
//! A [`ReceiverAdapter`] is the only way the bridge talks to a receiver: it
//! yields high-level [`AdapterEvent`]s and accepts **only**
//! [`AllowlistedCommandFrame`]s for transmission. Because the allowlist is
//! enforced by the type system, no adapter implementation can be asked to
//! transmit a setting write, a clock sync, a storage format or a firmware
//! command.
//!
//! [`ReceiverProtocolDecoder`] converts raw read-only DUML bytes into high
//! level adapter events. [`MockReceiverAdapter`] scripts those events
//! directly or feeds real DUML frames through the decoder, which makes the
//! safety scenarios reproducible without hardware.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::Arc;

use smb_core::event::RawButtonEvent;
use smb_core::identity::{TxObservation, TxSlot};
use smb_core::mode::AudioRoutingStatus;
use smb_core::safety::AllowlistedCommandFrame;
use smb_core::telemetry::TxTelemetry;
use smb_core::volume_suppression::VolumeSuppressionGate;

use crate::duml::{
    classify_receiver_model, decode_incoming, DecodedMessage, DumlFrame, FirmwareVersion,
    FrameParser, IdentityPush, ReceiverModel, UnknownFrameTracker, V1Heartbeat, V2StatusPush,
    VersionResponse,
};

/// Error returned by a receiver adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    /// Transport-level failure carrying a human-readable message.
    Transport(String),
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(message) => write!(f, "receiver adapter transport error: {message}"),
        }
    }
}

impl std::error::Error for AdapterError {}

/// Model and firmware information reported by a receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverInfo {
    /// Stable adapter-local receiver instance identifier.
    pub rx_instance_id: String,
    /// Receiver model classified from Get version / product name.
    pub model: ReceiverModel,
    /// Hardware name from a Get version response (for example `DM203_RX`).
    pub hardware_name: Option<String>,
    /// Product name from a v2 identity push (for example `DJI Mic Mini 2S`).
    pub product_name: Option<String>,
    /// Firmware version reported by the receiver.
    pub firmware: Option<FirmwareVersion>,
}

/// High-level event produced by a receiver adapter.
///
/// Events are already decoded from the transport; the engine never sees raw
/// bytes except through the diagnostics in [`AdapterEvent::ProtocolUnknown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterEvent {
    /// A receiver was enumerated and its read-only stream can be consumed.
    ReceiverConnected {
        /// Stable adapter-local receiver instance identifier.
        rx_instance_id: String,
        /// Receiver hardware serial if already known.
        rx_serial: Option<String>,
    },
    /// A receiver was removed (unplugged or the transport closed).
    ReceiverDisconnected {
        /// Stable adapter-local receiver instance identifier.
        rx_instance_id: String,
    },
    /// The current transmitter observations of one receiver. This replaces
    /// everything previously reported for that receiver; slots that are
    /// absent from the list are no longer connected.
    TransmitterSnapshot {
        /// Stable adapter-local receiver instance identifier.
        rx_instance_id: String,
        /// Receiver hardware serial if known.
        rx_serial: Option<String>,
        /// One observation per slot the receiver currently reports.
        observations: Vec<TxObservation>,
    },
    /// Read-only telemetry (battery, charging, mute, recording) of the
    /// transmitters one receiver currently reports. It replaces everything
    /// previously reported for that receiver and never takes part in
    /// identity resolution. Only emitted when the values changed.
    TransmitterTelemetry {
        /// Stable adapter-local receiver instance identifier.
        rx_instance_id: String,
        /// One entry per connected slot that reported telemetry.
        telemetry: Vec<TxTelemetry>,
    },
    /// A raw button input edge from the receiver.
    Button(RawButtonEvent),
    /// Audio routing telemetry derived from passive status/heartbeat pushes.
    AudioRouting {
        /// Stable adapter-local receiver instance identifier.
        rx_instance_id: String,
        /// Reported audio routing status (never a button mode).
        status: AudioRoutingStatus,
    },
    /// Receiver identity/model/firmware information.
    ReceiverInfo(ReceiverInfo),
    /// A frame the read-only decoder does not recognise. It is recorded for
    /// diagnostics and never acted upon.
    ProtocolUnknown {
        /// Receiver instance that produced the frame, if known.
        rx_instance_id: Option<String>,
        /// Human-readable diagnostic summary.
        detail: String,
    },
    /// An unrelated USB device notification. The bridge must not react to it.
    UnrelatedUsbDevice {
        /// Human-readable device description.
        description: String,
    },
}

/// Callback an adapter may invoke (from any thread) right after queuing a
/// latency-sensitive event, so the owner drains it without waiting for its
/// next periodic tick. It must never block.
pub type EventWaker = Arc<dyn Fn() + Send + Sync>;

/// Transport abstraction for a receiver.
///
/// Implementations expose decoded events and accept only allowlisted frames
/// for transmission. There is deliberately no method that accepts raw bytes.
pub trait ReceiverAdapter {
    /// Error type returned by the transport.
    type Error: std::error::Error;

    /// Drain all events currently available, in order.
    fn drain_events(&mut self) -> Result<Vec<AdapterEvent>, Self::Error>;

    /// Full resynchronisation (after sleep resume or a topology reset): queue
    /// `ReceiverDisconnected` followed by `ReceiverConnected` for every
    /// receiver that is still open, and look for new devices immediately.
    fn rescan(&mut self) {}

    /// Incremental device lookup (after a device arrival/removal notice).
    /// Already known receivers are left untouched.
    fn refresh_devices(&mut self) {}

    /// Register the callback invoked when a button or presence event is queued.
    fn set_waker(&mut self, _waker: EventWaker) {}

    /// Transmit one allowlisted read-only frame.
    ///
    /// The parameter type guarantees that no frame outside the read-only
    /// allowlist can reach this method.
    fn transmit(&mut self, frame: &AllowlistedCommandFrame) -> Result<(), Self::Error>;

    /// Optional DJI volume-up suppression gate shared with the live HID
    /// reader.
    ///
    /// Only adapters that read real hardware return the shared gate: the
    /// runtime then updates its policy and may install the keyboard hook while
    /// Skydive can be operated (automatic, no user setting). Mock, dry-run and
    /// `--self-check` adapters
    /// return `None`, so no hook is ever installed on those paths.
    fn volume_suppression_gate(&self) -> Option<Arc<VolumeSuppressionGate>> {
        None
    }
}

/// Per-receiver read-only DUML decoder that produces [`AdapterEvent`]s.
///
/// The decoder only consumes incoming frames; it never builds or transmits
/// commands. Unknown frames are counted and stored in the embedded
/// [`UnknownFrameTracker`].
#[derive(Debug)]
pub struct ReceiverProtocolDecoder {
    rx_instance_id: String,
    parser: FrameParser,
    tracker: UnknownFrameTracker,
    rx_serial: Option<String>,
    tx_serials: BTreeMap<TxSlot, Option<String>>,
    tx_present: BTreeMap<TxSlot, bool>,
    /// Last telemetry reported to the engine (`None` before the first push).
    tx_telemetry: Option<Vec<TxTelemetry>>,
    audio_routing: AudioRoutingStatus,
    model: ReceiverModel,
    hardware_name: Option<String>,
    product_name: Option<String>,
    firmware: Option<FirmwareVersion>,
    info_reported: bool,
}

impl ReceiverProtocolDecoder {
    /// Create a decoder for one receiver instance.
    pub fn new(rx_instance_id: impl Into<String>) -> Self {
        let mut tx_serials = BTreeMap::new();
        tx_serials.insert(TxSlot::Tx1, None);
        tx_serials.insert(TxSlot::Tx2, None);
        let mut tx_present = BTreeMap::new();
        tx_present.insert(TxSlot::Tx1, false);
        tx_present.insert(TxSlot::Tx2, false);
        Self {
            rx_instance_id: rx_instance_id.into(),
            parser: FrameParser::new(),
            tracker: UnknownFrameTracker::new(),
            rx_serial: None,
            tx_serials,
            tx_present,
            tx_telemetry: None,
            audio_routing: AudioRoutingStatus::Unverified,
            model: ReceiverModel::Unknown,
            hardware_name: None,
            product_name: None,
            firmware: None,
            info_reported: false,
        }
    }

    /// The receiver instance identifier.
    pub fn rx_instance_id(&self) -> &str {
        &self.rx_instance_id
    }

    /// Last receiver serial reported by identity information.
    pub fn rx_serial(&self) -> Option<&str> {
        self.rx_serial.as_deref()
    }

    /// The unknown frame tracker for diagnostics.
    pub fn tracker(&self) -> &UnknownFrameTracker {
        &self.tracker
    }

    /// Bytes discarded while resynchronising the frame parser.
    pub fn discarded_bytes(&self) -> u64 {
        self.parser.discarded_bytes()
    }

    /// Feed raw read-only DUML bytes and return the events decoded from the
    /// complete frames they contain.
    pub fn feed_bytes(&mut self, bytes: &[u8], timestamp_ms: u64) -> Vec<AdapterEvent> {
        let frames = self.parser.push_bytes(bytes);
        let mut events = Vec::new();
        for frame in &frames {
            events.extend(self.handle_frame(frame, timestamp_ms));
        }
        events
    }

    fn handle_frame(&mut self, frame: &DumlFrame, timestamp_ms: u64) -> Vec<AdapterEvent> {
        self.tracker.observe(frame, timestamp_ms);
        match decode_incoming(frame) {
            Some(message) => self.handle_message(message),
            None => vec![AdapterEvent::ProtocolUnknown {
                rx_instance_id: Some(self.rx_instance_id.clone()),
                detail: format!(
                    "unrecognised DUML frame (set {:#04x}, id {:#04x}, {} bytes)",
                    frame.cmd_set(),
                    frame.cmd_id(),
                    frame.len()
                ),
            }],
        }
    }

    fn handle_message(&mut self, message: DecodedMessage) -> Vec<AdapterEvent> {
        let mut events = Vec::new();
        match message {
            DecodedMessage::V1Heartbeat(heartbeat) => {
                self.handle_v1_heartbeat(heartbeat, &mut events);
            }
            DecodedMessage::V2Status(status) => {
                self.handle_v2_status(status, &mut events);
            }
            DecodedMessage::V2Identity(identity) => {
                self.handle_v2_identity(identity, &mut events);
            }
            DecodedMessage::V2Level(_) => {}
            DecodedMessage::V2KeepAlive => {}
            DecodedMessage::VersionResponse(response) => {
                self.handle_version_response(response, &mut events);
            }
        }
        events
    }

    fn handle_v1_heartbeat(&mut self, heartbeat: V1Heartbeat, events: &mut Vec<AdapterEvent>) {
        for slot in heartbeat.tx {
            let present = slot.present;
            let key = slot.slot;
            let was_present = self.tx_present.get(&key).copied().unwrap_or(false);
            if present {
                self.tx_serials.insert(key, slot.serial.clone());
            } else if was_present {
                // A disconnected slot must not keep a stale serial.
                self.tx_serials.insert(key, None);
            }
            self.tx_present.insert(key, present);
        }
        if let Some(serial) = heartbeat.rx.serial.clone() {
            self.rx_serial = Some(serial);
        }
        self.audio_routing = heartbeat.rx.audio_routing_status();
        events.push(AdapterEvent::AudioRouting {
            rx_instance_id: self.rx_instance_id.clone(),
            status: self.audio_routing,
        });
        if !self.info_reported {
            self.info_reported = true;
            self.firmware = Some(heartbeat.rx.firmware);
            events.push(self.receiver_info_event());
        }
        events.push(self.snapshot_event());
    }

    fn handle_v2_status(&mut self, status: V2StatusPush, events: &mut Vec<AdapterEvent>) {
        let present = [
            status.connected_tx_mask & 0x01 != 0,
            status.connected_tx_mask & 0x02 != 0,
        ];
        for (slot, now_present) in [TxSlot::Tx1, TxSlot::Tx2].into_iter().zip(present) {
            let was_present = self.tx_present.get(&slot).copied().unwrap_or(false);
            if was_present && !now_present {
                // The previously connected transmitter left this slot; do not
                // keep its serial around for a future different transmitter.
                self.tx_serials.insert(slot, None);
            }
            self.tx_present.insert(slot, now_present);
        }
        self.audio_routing = status.audio_routing_status();
        events.push(AdapterEvent::AudioRouting {
            rx_instance_id: self.rx_instance_id.clone(),
            status: self.audio_routing,
        });
        events.push(self.snapshot_event());

        // Telemetry travels separately from the identity snapshot and is only
        // reported for slots the connectivity bitmask marks as connected.
        let telemetry: Vec<TxTelemetry> = status
            .slots
            .iter()
            .filter_map(|slot| {
                let tx_slot = slot.tx_slot()?;
                if !self.tx_present.get(&tx_slot).copied().unwrap_or(false) {
                    return None;
                }
                Some(TxTelemetry {
                    slot: tx_slot,
                    battery_gauge_raw: slot.battery_gauge,
                    charging: slot.charging,
                    muted: slot.muted,
                    recording: slot.recording,
                    noise_cancelling: slot.noise_cancelling_enabled,
                    gain_db: slot.gain_db,
                })
            })
            .collect();
        if self.tx_telemetry.as_ref() != Some(&telemetry) {
            self.tx_telemetry = Some(telemetry.clone());
            events.push(AdapterEvent::TransmitterTelemetry {
                rx_instance_id: self.rx_instance_id.clone(),
                telemetry,
            });
        }
    }

    fn handle_v2_identity(&mut self, identity: IdentityPush, events: &mut Vec<AdapterEvent>) {
        let mut rx_updated = false;
        for unit in identity.units {
            if unit.is_receiver() {
                if let Some(serial) = unit.serial {
                    self.rx_serial = Some(serial);
                    rx_updated = true;
                }
                if let Some(firmware) = unit.firmware {
                    self.firmware = Some(firmware);
                    rx_updated = true;
                }
                if let Some(product_name) = unit.product_name {
                    if self.model == ReceiverModel::Unknown {
                        self.model = classify_receiver_model(None, Some(&product_name));
                    }
                    self.product_name = Some(product_name);
                    rx_updated = true;
                }
            } else if let Some(slot) = unit.tx_slot() {
                // The identity push is authoritative for the slot: a missing
                // or invalid serial clears any previous value (fail closed).
                self.tx_serials.insert(slot, unit.serial);
            }
        }
        if rx_updated {
            self.info_reported = true;
            events.push(self.receiver_info_event());
        }
        events.push(self.snapshot_event());
    }

    fn handle_version_response(
        &mut self,
        response: VersionResponse,
        events: &mut Vec<AdapterEvent>,
    ) {
        self.model = response.model();
        self.hardware_name = Some(response.hardware_name);
        self.firmware = Some(response.firmware);
        self.info_reported = true;
        events.push(self.receiver_info_event());
    }

    fn receiver_info_event(&self) -> AdapterEvent {
        AdapterEvent::ReceiverInfo(ReceiverInfo {
            rx_instance_id: self.rx_instance_id.clone(),
            model: self.model,
            hardware_name: self.hardware_name.clone(),
            product_name: self.product_name.clone(),
            firmware: self.firmware,
        })
    }

    fn snapshot_event(&self) -> AdapterEvent {
        let mut observations = Vec::new();
        for slot in [TxSlot::Tx1, TxSlot::Tx2] {
            if !self.tx_present.get(&slot).copied().unwrap_or(false) {
                continue;
            }
            let tx_serial = self.tx_serials.get(&slot).cloned().flatten();
            observations.push(TxObservation {
                rx_instance_id: self.rx_instance_id.clone(),
                rx_serial: self.rx_serial.clone(),
                slot,
                tx_serial,
            });
        }
        AdapterEvent::TransmitterSnapshot {
            rx_instance_id: self.rx_instance_id.clone(),
            rx_serial: self.rx_serial.clone(),
            observations,
        }
    }
}

/// In-memory [`ReceiverAdapter`] for scripted and DUML-driven tests.
#[derive(Debug, Default)]
pub struct MockReceiverAdapter {
    events: VecDeque<AdapterEvent>,
    decoders: BTreeMap<String, ReceiverProtocolDecoder>,
    transmitted: Vec<AllowlistedCommandFrame>,
    fail_next_transmit: Option<String>,
    rescans: usize,
}

impl MockReceiverAdapter {
    /// Create an empty mock adapter.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many full resynchronisations were requested.
    pub fn rescan_count(&self) -> usize {
        self.rescans
    }

    /// Queue an arbitrary adapter event.
    pub fn push_event(&mut self, event: AdapterEvent) {
        self.events.push_back(event);
    }

    /// Queue a receiver connection event and start a fresh protocol decoder.
    pub fn connect_receiver(&mut self, rx_instance_id: &str, rx_serial: Option<&str>) {
        self.decoders.insert(
            rx_instance_id.to_string(),
            ReceiverProtocolDecoder::new(rx_instance_id),
        );
        self.events.push_back(AdapterEvent::ReceiverConnected {
            rx_instance_id: rx_instance_id.to_string(),
            rx_serial: rx_serial.map(str::to_string),
        });
    }

    /// Queue a receiver disconnect event and drop its protocol decoder.
    pub fn disconnect_receiver(&mut self, rx_instance_id: &str) {
        self.decoders.remove(rx_instance_id);
        self.events.push_back(AdapterEvent::ReceiverDisconnected {
            rx_instance_id: rx_instance_id.to_string(),
        });
    }

    /// Queue a complete transmitter snapshot for one receiver.
    pub fn set_observations(
        &mut self,
        rx_instance_id: &str,
        rx_serial: Option<&str>,
        observations: Vec<TxObservation>,
    ) {
        self.events.push_back(AdapterEvent::TransmitterSnapshot {
            rx_instance_id: rx_instance_id.to_string(),
            rx_serial: rx_serial.map(str::to_string),
            observations,
        });
    }

    /// Queue a raw button event.
    pub fn push_button(&mut self, event: RawButtonEvent) {
        self.events.push_back(AdapterEvent::Button(event));
    }

    /// Queue an unrelated USB device notification.
    pub fn push_unrelated_usb_device(&mut self, description: &str) {
        self.events.push_back(AdapterEvent::UnrelatedUsbDevice {
            description: description.to_string(),
        });
    }

    /// Feed raw DUML bytes as if they arrived from `rx_instance_id`.
    ///
    /// If this is the first traffic for the instance, a
    /// [`AdapterEvent::ReceiverConnected`] event is queued first.
    pub fn feed_duml_bytes(&mut self, rx_instance_id: &str, bytes: &[u8], timestamp_ms: u64) {
        if !self.decoders.contains_key(rx_instance_id) {
            self.events.push_back(AdapterEvent::ReceiverConnected {
                rx_instance_id: rx_instance_id.to_string(),
                rx_serial: None,
            });
        }
        let decoder = self
            .decoders
            .entry(rx_instance_id.to_string())
            .or_insert_with(|| ReceiverProtocolDecoder::new(rx_instance_id));
        let events = decoder.feed_bytes(bytes, timestamp_ms);
        self.events.extend(events);
    }

    /// Feed a whitespace-separated hex DUML frame.
    pub fn feed_duml_hex(
        &mut self,
        rx_instance_id: &str,
        hex: &str,
        timestamp_ms: u64,
    ) -> Result<(), AdapterError> {
        let bytes = parse_hex(hex)?;
        self.feed_duml_bytes(rx_instance_id, &bytes, timestamp_ms);
        Ok(())
    }

    /// The read-only decoder for a connected receiver instance, if any.
    pub fn decoder(&self, rx_instance_id: &str) -> Option<&ReceiverProtocolDecoder> {
        self.decoders.get(rx_instance_id)
    }

    /// Frames transmitted so far.
    pub fn transmitted(&self) -> &[AllowlistedCommandFrame] {
        &self.transmitted
    }

    /// Number of frames transmitted so far.
    pub fn transmitted_count(&self) -> usize {
        self.transmitted.len()
    }

    /// Forget the transmission log.
    pub fn clear_transmitted(&mut self) {
        self.transmitted.clear();
    }

    /// Make the next [`ReceiverAdapter::transmit`] fail with `message`.
    pub fn fail_next_transmit(&mut self, message: &str) {
        self.fail_next_transmit = Some(message.to_string());
    }
}

impl ReceiverAdapter for MockReceiverAdapter {
    type Error = AdapterError;

    fn drain_events(&mut self) -> Result<Vec<AdapterEvent>, Self::Error> {
        Ok(self.events.drain(..).collect())
    }

    fn transmit(&mut self, frame: &AllowlistedCommandFrame) -> Result<(), Self::Error> {
        if let Some(message) = self.fail_next_transmit.take() {
            return Err(AdapterError::Transport(message));
        }
        self.transmitted.push(frame.clone());
        Ok(())
    }

    fn rescan(&mut self) {
        self.rescans += 1;
    }
}

fn parse_hex(hex: &str) -> Result<Vec<u8>, AdapterError> {
    hex.split_whitespace()
        .map(|token| {
            u8::from_str_radix(token, 16).map_err(|_| {
                AdapterError::Transport(format!("invalid hex token `{token}` in DUML fixture"))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS_1TX: &str = "55 56 04 67 5A 02 00 01 00 5B 03 03 46 00 03 00 00 00 00 20 28 31 00 00 00 00 00 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 02 00 00 00 10 00 00 00 02 02 00 00 00 1A 00 34 00 01 00 78 00 FA 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 C7 1D";
    const IDENTITY: &str = "55 B8 04 CE 5A 02 00 03 00 5B 03 03 A8 00 01 00 00 00 00 12 01 00 00 02 52 58 30 30 30 30 30 30 30 30 30 30 30 31 04 00 00 00 00 06 41 31 42 32 43 33 06 00 00 00 00 0C 44 4A 49 20 4D 69 63 20 4D 69 6E 69 01 01 00 00 00 12 0A 00 01 03 54 58 31 30 30 30 30 30 30 30 30 30 30 31 04 01 00 00 00 06 44 34 45 35 46 36 06 01 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 01 02 00 00 00 12 0B 00 02 04 54 58 32 30 30 30 30 30 30 30 30 30 30 31 04 02 00 00 00 06 41 37 42 38 43 39 06 02 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 22 19";
    const VERRESP_DM203: &str = "55 2B 04 58 5A 02 00 01 80 00 01 00 01 44 4D 32 30 33 5F 52 58 00 00 00 00 00 00 00 00 10 05 19 63 0A 00 01 03 01 00 00 00 0E 88";

    #[test]
    fn status_and_identity_pushes_become_observations_and_routing() {
        let mut decoder = ReceiverProtocolDecoder::new("rx-1");
        let events = decoder.feed_bytes(&parse_hex(IDENTITY).unwrap(), 10);
        assert!(events.iter().any(|event| matches!(
            event,
            AdapterEvent::ReceiverInfo(info) if info.model == ReceiverModel::Unknown && info.product_name.as_deref() == Some("DJI Mic Mini")
        )));
        let events = decoder.feed_bytes(&parse_hex(STATUS_1TX).unwrap(), 20);
        let snapshot = events
            .iter()
            .find_map(|event| match event {
                AdapterEvent::TransmitterSnapshot { observations, .. } => Some(observations),
                _ => None,
            })
            .expect("status push yields a snapshot");
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].slot, TxSlot::Tx2);
        assert_eq!(snapshot[0].tx_serial.as_deref(), Some("TX200000000001"));
        assert_eq!(snapshot[0].rx_serial.as_deref(), Some("RX000000000001"));
        assert!(events.iter().any(|event| matches!(
            event,
            AdapterEvent::AudioRouting { status, .. } if *status == AudioRoutingStatus::MonoMixed
        )));
    }

    #[test]
    fn version_response_classifies_receiver_model() {
        let mut decoder = ReceiverProtocolDecoder::new("rx-2");
        let events = decoder.feed_bytes(&parse_hex(VERRESP_DM203).unwrap(), 5);
        let info = events
            .iter()
            .find_map(|event| match event {
                AdapterEvent::ReceiverInfo(info) => Some(info),
                _ => None,
            })
            .expect("version response yields receiver info");
        assert_eq!(info.model, ReceiverModel::MicMini2S);
        assert_eq!(info.hardware_name.as_deref(), Some("DM203_RX"));
        assert_eq!(
            info.firmware.map(|fw| fw.to_string()).as_deref(),
            Some("3.1.0.10")
        );
        assert_eq!(decoder.rx_serial(), None);
    }

    #[test]
    fn unknown_frames_are_reported_and_tracked_not_decoded() {
        let mut decoder = ReceiverProtocolDecoder::new("rx-3");
        let events = decoder.feed_bytes(
            &parse_hex("55 0E 04 66 5A 02 00 09 00 5B 05 03 67 C9").unwrap(),
            15,
        );
        assert!(matches!(
            events.as_slice(),
            [AdapterEvent::ProtocolUnknown { .. }]
        ));
        assert_eq!(decoder.tracker().unknown_frame_count(), 1);
    }

    #[test]
    fn mock_adapter_drains_scripted_events_and_records_transmissions() {
        let mut adapter = MockReceiverAdapter::new();
        adapter.connect_receiver("rx-1", Some("RX1"));
        adapter.push_unrelated_usb_device("USB audio headset");
        let frame = crate::duml::build_get_version_v2(7);
        adapter.transmit(&frame).expect("mock transmit succeeds");
        adapter.fail_next_transmit("cable unplugged");
        assert!(adapter.transmit(&frame).is_err());
        assert_eq!(adapter.transmitted_count(), 1);

        let events = adapter.drain_events().unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], AdapterEvent::ReceiverConnected { .. }));
        assert!(matches!(
            &events[1],
            AdapterEvent::UnrelatedUsbDevice { .. }
        ));
        assert!(adapter.drain_events().unwrap().is_empty());
    }

    #[test]
    fn fragmented_duml_bytes_are_reassembled() {
        let mut decoder = ReceiverProtocolDecoder::new("rx-4");
        let bytes = parse_hex(STATUS_1TX).unwrap();
        let mut events = decoder.feed_bytes(&bytes[..10], 1);
        assert!(events.is_empty());
        events.extend(decoder.feed_bytes(&bytes[10..], 2));
        assert!(events
            .iter()
            .any(|event| matches!(event, AdapterEvent::TransmitterSnapshot { .. })));
    }
}
