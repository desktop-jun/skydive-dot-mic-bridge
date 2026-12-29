//! Bridge engine that wires adapter events through attribution, the mode
//! gate, gesture recognition and the listening guard into an [`ActionTarget`].
//!
//! The engine is fail-closed at every step:
//!
//! * a button event without a [`TxAttribution::Verified`] transmitter identity
//!   never reaches the gesture recognizer as an actionable event;
//! * an AI action is re-checked against the live attribution, transmitter mode
//!   and capability matrix immediately before the target is touched;
//! * an unknown Skydive listening state is never toggled;
//! * the [`ListenGuard`] only ever stops an app-owned session, and only when
//!   the target's listening state is confirmed.
//!
//! Receiver-unit consent: a zero-driver HID press carries no transmitter
//! identity, so the user consents per receiver. The consent is created only by
//! a real button press requested through
//! [`BridgeEngine::begin_press_to_consent`] (that press runs no action), is
//! stored in [`AppConfig::receiver_consents`], and survives restart,
//! sleep/resume and re-plugging; only an explicit switch-off or revoke
//! disables it.

use std::collections::{BTreeMap, BTreeSet};

use smb_core::capabilities::{Capability, CapabilityMatrix, SupportState};
use smb_core::config::AppConfig;
use smb_core::event::{
    ButtonKind, EventEvidence, NormalizedButtonEvent, RawButtonAction, RawButtonEvent,
};
use smb_core::gesture::{AiAction, CancelReason, GestureOutput, GestureRecognizer, GestureSource};
use smb_core::identity::{
    receiver_consent_key, IdentityError, TxAttribution, TxId, TxIdentityResolver, TxObservation,
    TxSlot, MAX_SERIAL_LEN,
};
use smb_core::mode::{AudioRoutingStatus, GateDecision, GateDenial, ModeGate, TxMode};
use smb_core::parse_device_id;
use smb_core::status::{
    plan_single_press, NoActionReason, PressFeedback, PressPlan, PressReadiness,
};
use smb_core::target::{
    ActionTarget, GuardEvent, GuardTrigger, ListenGuard, ListeningState, TargetResult,
};
use smb_core::telemetry::TxTelemetry;

use crate::adapter::{AdapterEvent, ReceiverAdapter, ReceiverInfo};
use crate::duml::build_get_version_v2;

/// Maximum number of characters kept for a user-chosen transmitter display
/// name. The name is cosmetic and never participates in identity resolution.
pub const MAX_DISPLAY_NAME_CHARS: usize = 32;

/// How long the engine waits for the consenting button press after
/// [`BridgeEngine::begin_press_to_consent`] before giving up.
pub const PRESS_TO_CONSENT_TIMEOUT_MS: u64 = 60_000;

/// After the press that granted consent, further lower-button presses of the
/// same receiver are ignored for this long, so a switch bounce or an
/// accidental double press cannot start listening.
pub const CONSENT_SETTLE_MS: u64 = 1_500;

fn receiver_requires_hid_consent(rx_instance_id: &str) -> bool {
    parse_device_id(rx_instance_id)
        .is_some_and(|device| device.is_dji() && !device.hid_button_verified_on_hardware())
}

/// How long after a listening start that could not be confirmed in time the
/// engine still takes listening that turns on to be that start.
///
/// Skydive connects for a few seconds before it shows "Listening". When that
/// outlasts the target's confirming wait the press ends as
/// [`ActionOutcome::Unconfirmed`], and the session that begins a moment later
/// must still be owned by the [`ListenGuard`]: otherwise neither the
/// listening time limit nor the stop at exit would cover it.
pub const LATE_START_CONFIRM_MS: u64 = 15_000;

/// What the user is told when listening started.
const LISTENING_STARTED_MESSAGE_JA: &str = "Skydive の聞き取りを始めました";

/// A press-to-consent request that is waiting for the real button press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingConsent {
    /// Receiver whose lower button must be pressed.
    pub rx_instance_id: String,
    /// Engine-clock time after which the request expires.
    pub deadline_ms: u64,
    /// Wall-clock time recorded with the consent (milliseconds since the
    /// Unix epoch), supplied by the caller when the request started.
    pub consent_unix_ms: u64,
}

/// Why a press-to-consent request could not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsentRefusal {
    /// No receiver is connected.
    NoReceiver,
    /// More than one receiver is connected; a press could not be tied to one.
    MultipleReceivers,
    /// The lower-button short press is not verified for this receiver, so a
    /// consent could never lead to an action.
    CapabilityUnverified,
    /// Individual transmitters are observed (Bulk access). Presses are then
    /// attributed per transmitter, so a receiver-unit consent would not be
    /// what decides and must not be promised.
    TransmittersVisible,
}

impl ConsentRefusal {
    /// One plain-Japanese sentence for the user.
    pub const fn message_ja(self) -> &'static str {
        match self {
            Self::NoReceiver => "受信機が見つからないため、許可の手順を始められません。受信機を PC につないでください",
            Self::MultipleReceivers => "受信機が複数つながっているため、許可の手順を始められません。受信機を 1 台だけにしてください",
            Self::CapabilityUnverified => "この受信機では下ボタンの動作が未確認のため、許可の手順を始められません",
            Self::TransmittersVisible => "マイクを 1 台ずつ見分けられる状態のため、受信機単位の許可は使いません。マイクごとの切り替えを使ってください",
        }
    }
}

/// Why a pending press-to-consent request ended without a consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsentCancelReason {
    /// The user cancelled the request.
    UserCancelled,
    /// No press arrived within [`PRESS_TO_CONSENT_TIMEOUT_MS`].
    TimedOut,
    /// A receiver was connected or disconnected while waiting.
    TopologyChanged,
    /// The system suspended or resumed while waiting.
    SleepResume,
    /// The application is exiting.
    AppExit,
}

impl ConsentCancelReason {
    /// One plain-Japanese sentence for the user.
    pub const fn message_ja(self) -> &'static str {
        match self {
            Self::UserCancelled => "許可の手順を取り消しました",
            Self::TimedOut => "下ボタンが押されなかったため、許可の手順を終了しました",
            Self::TopologyChanged => "受信機の接続が変わったため、許可の手順を終了しました",
            Self::SleepResume => "スリープのため、許可の手順を終了しました",
            Self::AppExit => "アプリを終了するため、許可の手順を終了しました",
        }
    }
}

/// Result of an AI action attempted by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Skydive listening was started and confirmed by the target. The
    /// [`ListenGuard`] now owns the session.
    ListeningStarted,
    /// Skydive listening was stopped and confirmed by the target.
    ListeningStopped,
    /// The running Skydive task was stopped and confirmed by the target.
    TaskStopped,
    /// The operation was not attempted (state unknown, not applicable, or the
    /// mode gate refused the action at execution time).
    Skipped(String),
    /// The target rejected or did not confirm the operation. This is a
    /// warning condition.
    Unconfirmed(String),
}

impl ActionOutcome {
    /// True only for confirmed target operations.
    pub const fn is_confirmed(&self) -> bool {
        matches!(
            self,
            Self::ListeningStarted | Self::ListeningStopped | Self::TaskStopped
        )
    }

    /// True when the target did not confirm a requested operation.
    pub const fn is_warning(&self) -> bool {
        matches!(self, Self::Unconfirmed(_))
    }

    /// Optional human-readable detail for skipped or unconfirmed outcomes.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Skipped(detail) | Self::Unconfirmed(detail) => Some(detail),
            _ => None,
        }
    }
}

/// Event emitted by the [`BridgeEngine`] for observation, UI and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// An AI action produced by the gesture recognizer was evaluated.
    Action {
        /// Requested action.
        action: AiAction,
        /// Gesture that produced the action.
        source: GestureSource,
        /// Verified transmitter identity the action belongs to.
        tx_id: TxId,
        /// Receiver instance that delivered the button input.
        rx_instance_id: String,
        /// Gesture timestamp in milliseconds.
        at_ms: u64,
        /// What the engine actually did.
        outcome: ActionOutcome,
        /// What to tell the user about this press (always present, also
        /// when nothing was done).
        feedback: PressFeedback,
    },
    /// The mode gate refused a lower-link button event.
    GateDenied {
        /// Receiver instance of the button event.
        rx_instance_id: String,
        /// Button kind.
        button: ButtonKind,
        /// Raw action.
        action: RawButtonAction,
        /// Gate decision detail.
        denial: GateDenial,
        /// What to tell the user about this press.
        feedback: PressFeedback,
    },
    /// A button that can never trigger AI actions was ignored by the engine.
    ButtonIgnored {
        /// Receiver instance of the button event.
        rx_instance_id: String,
        /// Button kind.
        button: ButtonKind,
        /// Raw action.
        action: RawButtonAction,
        /// What to tell the user about this press.
        feedback: PressFeedback,
    },
    /// Pending gestures were cancelled.
    GestureCancelled {
        /// Cancellation reason.
        reason: CancelReason,
        /// Number of pending gestures cancelled.
        count: usize,
    },
    /// The listening guard produced an event (including warning events).
    Guard(GuardEvent),
    /// Master switch state changed.
    MasterSwitchChanged {
        /// New master switch state.
        enabled: bool,
    },
    /// A transmitter profile mode changed.
    ModeChanged {
        /// Transmitter identity.
        tx_id: TxId,
        /// New mode.
        mode: TxMode,
    },
    /// A receiver instance connected.
    ReceiverConnected {
        /// Receiver instance identifier.
        rx_instance_id: String,
    },
    /// A receiver instance disconnected.
    ReceiverDisconnected {
        /// Receiver instance identifier.
        rx_instance_id: String,
    },
    /// Receiver identity/model/firmware information was reported.
    ReceiverInfo(ReceiverInfo),
    /// Audio routing telemetry was reported.
    AudioRouting {
        /// Receiver instance identifier.
        rx_instance_id: String,
        /// Reported routing status.
        status: AudioRoutingStatus,
    },
    /// A protocol frame unknown to the read-only decoder was seen.
    ProtocolUnknown {
        /// Receiver instance that produced it, if known.
        rx_instance_id: Option<String>,
        /// Diagnostic detail.
        detail: String,
    },
    /// An unrelated USB device notification was ignored.
    UnrelatedUsbIgnored {
        /// Device description.
        description: String,
    },
    /// Manual bindings were revoked (for example after system resume).
    ManualBindingsRevoked {
        /// Number of bindings revoked.
        count: usize,
    },
    /// A read-only version request was handed to the adapter.
    VersionRequestSent {
        /// Receiver instance the request targets.
        rx_instance_id: String,
        /// DUML sequence number used.
        seq: u16,
    },
    /// The adapter reported a transport failure.
    AdapterError {
        /// Error detail.
        message: String,
    },
    /// Transmitter telemetry (battery, charging, mute, recording) changed.
    TxTelemetry {
        /// Receiver instance identifier.
        rx_instance_id: String,
        /// Current telemetry of every connected slot that reported any.
        telemetry: Vec<TxTelemetry>,
    },
    /// A press-to-consent request started: the next lower-button press on
    /// this receiver grants consent instead of running an action.
    PressToConsentStarted {
        /// Receiver whose button must be pressed.
        rx_instance_id: String,
        /// Engine-clock time after which the request expires.
        deadline_ms: u64,
    },
    /// A press-to-consent request could not start.
    PressToConsentRefused {
        /// Why.
        refusal: ConsentRefusal,
    },
    /// A pending press-to-consent request ended without a consent.
    PressToConsentCancelled {
        /// Why.
        reason: ConsentCancelReason,
    },
    /// A real lower-button press granted persistent receiver consent. The
    /// press itself ran no action. The configuration changed and must be
    /// saved by the caller.
    ReceiverConsentGranted {
        /// Receiver that was consented.
        rx_instance_id: String,
        /// What to tell the user about this press.
        feedback: PressFeedback,
    },
    /// The user switched a consented receiver's button control on or off.
    /// The configuration changed and must be saved by the caller.
    ReceiverButtonControlChanged {
        /// Receiver consent key.
        receiver_key: String,
        /// New switch state.
        enabled: bool,
    },
    /// The user removed a receiver's consent. The configuration changed and
    /// must be saved by the caller.
    ReceiverConsentRevoked {
        /// Receiver consent key.
        receiver_key: String,
    },
    /// A listening start that could not be confirmed in time was observed
    /// to have succeeded shortly afterwards (see
    /// [`LATE_START_CONFIRM_MS`]). The [`ListenGuard`] now owns the session,
    /// exactly as after a start that was confirmed at once.
    ListeningStartConfirmedLate {
        /// Transmitter identity whose press started it.
        tx_id: TxId,
        /// What to tell the user now; it replaces the earlier "could not be
        /// confirmed" feedback of that press.
        feedback: PressFeedback,
    },
}

impl EngineEvent {
    /// True for events that require user attention (unconfirmed stops, failed
    /// guard stops, adapter errors, or unconfirmed target operations).
    pub fn is_warning(&self) -> bool {
        match self {
            Self::Guard(event) => event.is_warning(),
            Self::Action { outcome, .. } => outcome.is_warning(),
            Self::AdapterError { .. } => true,
            _ => false,
        }
    }

    /// What to tell the user about the button press behind this event, if the
    /// event is about a press. Every press yields one, including presses that
    /// deliberately did nothing.
    pub fn feedback(&self) -> Option<&PressFeedback> {
        match self {
            Self::Action { feedback, .. }
            | Self::GateDenied { feedback, .. }
            | Self::ButtonIgnored { feedback, .. }
            | Self::ReceiverConsentGranted { feedback, .. }
            | Self::ListeningStartConfirmedLate { feedback, .. } => Some(feedback),
            _ => None,
        }
    }

    /// True when the event changed the persisted configuration (receiver
    /// consent or its switch), so the caller must save it.
    pub fn changes_persistent_config(&self) -> bool {
        matches!(
            self,
            Self::ReceiverConsentGranted { .. }
                | Self::ReceiverButtonControlChanged { .. }
                | Self::ReceiverConsentRevoked { .. }
        )
    }
}

/// The bridge engine.
///
/// `T` is the extensible action target (for example a Skydive controller) and
/// `A` is the receiver adapter. Neither is Skydive-specific in the core
/// abstraction: the target trait only exposes listening/task operations.
pub struct BridgeEngine<T: ActionTarget, A: ReceiverAdapter> {
    adapter: A,
    target: T,
    config: AppConfig,
    resolver: TxIdentityResolver,
    gate: ModeGate,
    capabilities: CapabilityMatrix,
    short_press_verifier: Option<fn(&str) -> bool>,
    recognizer: GestureRecognizer,
    guard: ListenGuard,
    connected_rx: BTreeSet<String>,
    rx_serial: BTreeMap<String, Option<String>>,
    observations_by_rx: BTreeMap<String, Vec<TxObservation>>,
    observations: Vec<TxObservation>,
    attributions: Vec<TxAttribution>,
    verified_by_tx: BTreeMap<TxId, (String, TxSlot)>,
    audio_routing: BTreeMap<String, AudioRoutingStatus>,
    receiver_info: BTreeMap<String, ReceiverInfo>,
    /// Explicit receiver-level manual bindings for zero-driver HID-only mode.
    /// These are only consulted while no transmitter observation exists for
    /// the single connected receiver, and are revoked on every topology
    /// change, unplug, resume, or once real transmitter observations arrive.
    rx_manual_bindings: BTreeMap<String, TxId>,
    /// Read-only transmitter telemetry per receiver and slot. Never used for
    /// identity or attribution.
    telemetry_by_rx: BTreeMap<String, BTreeMap<TxSlot, TxTelemetry>>,
    /// A press-to-consent request waiting for the real button press.
    consent_pending: Option<PendingConsent>,
    /// Receiver and event-clock time until which presses are ignored after a
    /// consent press (see [`CONSENT_SETTLE_MS`]).
    consent_settle: Option<(String, u64)>,
    /// Latest time passed to [`BridgeEngine::tick`]. Listening sessions and
    /// consent deadlines are measured on this clock only.
    clock_ms: u64,
    /// Whether a listening stop was requested and could not be confirmed.
    stop_unconfirmed: bool,
    /// A listening start that was issued but not confirmed in time: whose
    /// press it was and the engine-clock time of that press.
    start_unconfirmed: Option<(TxId, u64)>,
}

impl<T: ActionTarget, A: ReceiverAdapter> BridgeEngine<T, A> {
    /// Create an engine with the given configuration.
    ///
    /// Capabilities start as [`SupportState::Unverified`], the master switch
    /// and the Skydive auto-start flag follow the configuration (both default
    /// to off/false), and double press starts unsupported until
    /// [`Capability::LowerDoublePress`] is verified.
    pub fn new(adapter: A, target: T, config: AppConfig) -> Self {
        let gate = ModeGate::new(config.master_enabled);
        let recognizer = GestureRecognizer::with_window_ms(config.effective_double_tap_window_ms());
        Self {
            adapter,
            target,
            config,
            resolver: TxIdentityResolver::new(),
            gate,
            capabilities: CapabilityMatrix::default(),
            short_press_verifier: None,
            recognizer,
            guard: ListenGuard::new(),
            connected_rx: BTreeSet::new(),
            rx_serial: BTreeMap::new(),
            observations_by_rx: BTreeMap::new(),
            observations: Vec::new(),
            attributions: Vec::new(),
            verified_by_tx: BTreeMap::new(),
            audio_routing: BTreeMap::new(),
            receiver_info: BTreeMap::new(),
            rx_manual_bindings: BTreeMap::new(),
            telemetry_by_rx: BTreeMap::new(),
            consent_pending: None,
            consent_settle: None,
            clock_ms: 0,
            stop_unconfirmed: false,
            start_unconfirmed: None,
        }
    }

    /// Create an engine with [`AppConfig::default`].
    pub fn with_defaults(adapter: A, target: T) -> Self {
        Self::new(adapter, target, AppConfig::default())
    }

    /// Derive short-press support from the connected receiver instances.
    ///
    /// An empty topology or an unverified receiver keeps short press
    /// unverified. Without this verifier, callers manage the capability
    /// explicitly with [Self::set_capability].
    pub fn with_short_press_verifier(mut self, verifier: fn(&str) -> bool) -> Self {
        self.short_press_verifier = Some(verifier);
        self
    }

    /// Current configuration snapshot.
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// The receiver adapter.
    pub fn adapter(&self) -> &A {
        &self.adapter
    }

    /// Mutable access to the receiver adapter (for example to script a mock).
    pub fn adapter_mut(&mut self) -> &mut A {
        &mut self.adapter
    }

    /// The action target.
    pub fn target(&self) -> &T {
        &self.target
    }

    /// Mutable access to the action target (for example a test fake).
    pub fn target_mut(&mut self) -> &mut T {
        &mut self.target
    }

    /// The transmitter identity resolver.
    pub fn resolver(&self) -> &TxIdentityResolver {
        &self.resolver
    }

    /// The current capability matrix.
    pub fn capabilities(&self) -> &CapabilityMatrix {
        &self.capabilities
    }

    /// The listening guard.
    pub fn guard(&self) -> &ListenGuard {
        &self.guard
    }

    /// The gesture recognizer.
    pub fn recognizer(&self) -> &GestureRecognizer {
        &self.recognizer
    }

    /// Every currently connected transmitter observation across receivers.
    pub fn observations(&self) -> &[TxObservation] {
        &self.observations
    }

    /// Every current attribution, aligned with [`Self::observations`].
    pub fn attributions(&self) -> &[TxAttribution] {
        &self.attributions
    }

    /// The current attribution for one receiver slot, if the slot is observed.
    pub fn attribution_for(&self, rx_instance_id: &str, slot: TxSlot) -> Option<&TxAttribution> {
        let index = self
            .observations
            .iter()
            .position(|obs| obs.rx_instance_id == rx_instance_id && obs.slot == slot)?;
        self.attributions.get(index)
    }

    /// The last reported audio routing status for a receiver.
    pub fn audio_routing(&self, rx_instance_id: &str) -> Option<AudioRoutingStatus> {
        self.audio_routing.get(rx_instance_id).copied()
    }

    /// The last reported receiver identity information.
    pub fn receiver_info(&self, rx_instance_id: &str) -> Option<&ReceiverInfo> {
        self.receiver_info.get(rx_instance_id)
    }

    /// Drain the adapter and process every queued event.
    pub fn poll(&mut self) -> Vec<EngineEvent> {
        match self.adapter.drain_events() {
            Ok(events) => {
                let mut out = Vec::new();
                for event in events {
                    out.extend(self.handle_adapter_event(event));
                }
                out
            }
            Err(error) => vec![EngineEvent::AdapterError {
                message: error.to_string(),
            }],
        }
    }

    /// Process one adapter event.
    pub fn handle_adapter_event(&mut self, event: AdapterEvent) -> Vec<EngineEvent> {
        match event {
            AdapterEvent::ReceiverConnected {
                rx_instance_id,
                rx_serial,
            } => self.on_receiver_connected(rx_instance_id, rx_serial),
            AdapterEvent::ReceiverDisconnected { rx_instance_id } => {
                self.on_receiver_disconnected(&rx_instance_id)
            }
            AdapterEvent::TransmitterSnapshot {
                rx_instance_id,
                rx_serial,
                observations,
            } => self.on_transmitter_snapshot(rx_instance_id, rx_serial, observations),
            AdapterEvent::TransmitterTelemetry {
                rx_instance_id,
                telemetry,
            } => self.on_transmitter_telemetry(rx_instance_id, telemetry),
            AdapterEvent::Button(raw) => self.handle_button(raw),
            AdapterEvent::AudioRouting {
                rx_instance_id,
                status,
            } => {
                self.audio_routing.insert(rx_instance_id.clone(), status);
                vec![EngineEvent::AudioRouting {
                    rx_instance_id,
                    status,
                }]
            }
            AdapterEvent::ReceiverInfo(info) => {
                self.receiver_info
                    .insert(info.rx_instance_id.clone(), info.clone());
                vec![EngineEvent::ReceiverInfo(info)]
            }
            AdapterEvent::ProtocolUnknown {
                rx_instance_id,
                detail,
            } => vec![EngineEvent::ProtocolUnknown {
                rx_instance_id,
                detail,
            }],
            AdapterEvent::UnrelatedUsbDevice { description } => {
                vec![EngineEvent::UnrelatedUsbIgnored { description }]
            }
        }
    }

    /// Update one capability and re-synchronise gesture behaviour.
    pub fn set_capability(
        &mut self,
        capability: Capability,
        state: SupportState,
    ) -> Vec<EngineEvent> {
        if self.capabilities.get(capability) == state {
            return Vec::new();
        }
        self.capabilities.set(capability, state);
        let mut events = Vec::new();
        match capability {
            Capability::LowerDoublePress => {
                let cancelled = self
                    .recognizer
                    .set_double_press_supported(state.is_verified());
                if cancelled > 0 {
                    events.push(EngineEvent::GestureCancelled {
                        reason: CancelReason::DoublePressUnsupported,
                        count: cancelled,
                    });
                }
            }
            Capability::LowerShortPress if !state.is_verified() => {
                let cancelled = self
                    .recognizer
                    .cancel_all(CancelReason::CapabilityUnverified);
                if cancelled > 0 {
                    events.push(EngineEvent::GestureCancelled {
                        reason: CancelReason::CapabilityUnverified,
                        count: cancelled,
                    });
                }
            }
            _ => {}
        }
        events
    }

    fn refresh_short_press_capability(&mut self) -> Vec<EngineEvent> {
        let Some(verify) = self.short_press_verifier else {
            return Vec::new();
        };
        let verified =
            !self.connected_rx.is_empty() && self.connected_rx.iter().all(|id| verify(id));
        let state = if verified {
            SupportState::Verified
        } else {
            SupportState::Unverified
        };
        self.set_capability(Capability::LowerShortPress, state)
    }

    /// 下部リンクボタンの二連続押下を実機で確認済みかどうかを設定する。
    ///
    /// 設定値も更新し、能力マトリクスとジェスチャー認識器へ即時反映する。
    /// 未確認へ戻すときは保留中の二連続押下を取り消す。
    pub fn set_double_press_verified(&mut self, verified: bool) -> Vec<EngineEvent> {
        self.config.double_press_verified = verified;
        self.set_capability(
            Capability::LowerDoublePress,
            if verified {
                SupportState::Verified
            } else {
                SupportState::Unverified
            },
        )
    }

    /// スマート1回押し（タスク実行中の下側単押しでタスクを停止するか）を設定する。
    pub fn set_smart_single_press(&mut self, enabled: bool) {
        self.config.smart_single_press = enabled;
    }

    /// アプリ稼働中の DJI 由来 VK_VOLUME_UP 抑止オプションを設定する。
    ///
    /// 実際の武装・抑止は `VolumeSuppressionGate` が行い、この設定は
    /// ゲートのポリシーと設定ファイル保存へ反映される。
    pub fn set_suppress_dji_volume_up(&mut self, enabled: bool) {
        self.config.suppress_dji_volume_up = enabled;
    }

    /// Enable or disable the master switch.
    ///
    /// Disabling cancels every pending gesture and asks the listening guard to
    /// stop an app-owned listening session.
    pub fn set_master_enabled(&mut self, enabled: bool) -> Vec<EngineEvent> {
        self.config.master_enabled = enabled;
        self.gate.set_master_enabled(enabled);
        let mut events = vec![EngineEvent::MasterSwitchChanged { enabled }];
        if !enabled {
            let cancelled = self.recognizer.cancel_all(CancelReason::MasterDisabled);
            if cancelled > 0 {
                events.push(EngineEvent::GestureCancelled {
                    reason: CancelReason::MasterDisabled,
                    count: cancelled,
                });
            }
            let guard_event = self
                .guard
                .on_trigger(GuardTrigger::MasterDisabled, &mut self.target);
            events.push(self.guard_event(guard_event));
        }
        events
    }

    /// Change the mode of one transmitter profile.
    ///
    /// Pending gestures for that transmitter are cancelled. When the app owns
    /// a listening session started by that transmitter and it is switched to
    /// Normal, the listening guard attempts a safe stop.
    ///
    /// For a [`TxId::ReceiverScope`] identity the mode is the receiver's
    /// button-control switch: this call is forwarded to
    /// [`BridgeEngine::set_receiver_button_control`] and no per-TX profile is
    /// written.
    pub fn set_tx_mode(&mut self, tx_id: &TxId, mode: TxMode) -> Vec<EngineEvent> {
        if let TxId::ReceiverScope(key) = tx_id {
            return self.set_receiver_button_control(key, mode == TxMode::Skydive);
        }
        if self.config.tx_mode(tx_id) == mode {
            return Vec::new();
        }
        self.config.set_tx_mode(tx_id, mode);
        let mut events = vec![EngineEvent::ModeChanged {
            tx_id: tx_id.clone(),
            mode,
        }];
        let cancelled = self.recognizer.on_mode_changed(tx_id);
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::ModeChanged,
                count: cancelled,
            });
        }
        if mode == TxMode::Normal && self.guard.owned_by() == Some(tx_id) {
            let guard_event = self
                .guard
                .on_trigger(GuardTrigger::ModeChanged, &mut self.target);
            events.push(self.guard_event(guard_event));
        }
        events
    }

    /// Set or clear the user-facing display name of one transmitter profile.
    ///
    /// The name is cosmetic only: it never participates in identity
    /// resolution and is stored on the profile keyed by the real
    /// [`TxId::storage_key`]. An empty or whitespace-only name clears it.
    /// The name is trimmed and truncated to [`MAX_DISPLAY_NAME_CHARS`]
    /// characters. Returns `true` when the stored name changed.
    pub fn set_tx_display_name(&mut self, tx_id: &TxId, name: Option<&str>) -> bool {
        let sanitized = name
            .map(|raw| {
                raw.chars()
                    .filter(|ch| !ch.is_control())
                    .collect::<String>()
                    .trim()
                    .chars()
                    .take(MAX_DISPLAY_NAME_CHARS)
                    .collect::<String>()
            })
            .filter(|cleaned| !cleaned.is_empty());
        if let TxId::ReceiverScope(key) = tx_id {
            // The receiver consent owns the name; no per-TX profile is made.
            return match self.config.receiver_consents.get_mut(key) {
                Some(consent) if consent.display_name != sanitized => {
                    consent.display_name = sanitized;
                    true
                }
                _ => false,
            };
        }
        let profile = self.config.tx_profile_mut(tx_id);
        if profile.display_name == sanitized {
            return false;
        }
        profile.display_name = sanitized;
        true
    }

    /// Store (or clear) the user-configured Skydive launch shortcut text.
    ///
    /// The text is only validated and parsed by the action-target layer; the
    /// engine never guesses a default key combination and never presses keys
    /// on its own.
    pub fn set_launch_shortcut_text(&mut self, shortcut: Option<String>) {
        self.config.skydive_launch_shortcut = shortcut
            .map(|raw| raw.trim().to_string())
            .filter(|trimmed| !trimmed.is_empty());
    }

    /// Change the double-tap recognition window in milliseconds (clamped to
    /// the recognizer's safe range). Pending gestures are cancelled because
    /// their deadlines are no longer meaningful.
    pub fn set_double_tap_window_ms(&mut self, window_ms: u16) -> Vec<EngineEvent> {
        self.config.set_double_tap_window_ms(window_ms);
        let effective = self.config.effective_double_tap_window_ms();
        if effective == self.recognizer.window_ms() {
            return Vec::new();
        }
        let mut events = Vec::new();
        let cancelled = self
            .recognizer
            .cancel_all(CancelReason::ConfigurationChanged);
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::ConfigurationChanged,
                count: cancelled,
            });
        }
        let double_press = self.recognizer.double_press_supported();
        let mut recognizer = GestureRecognizer::with_window_ms(effective);
        recognizer.set_double_press_supported(double_press);
        self.recognizer = recognizer;
        events
    }

    /// Register an explicit manual binding for a transmitter whose hardware
    /// serial is unavailable. The binding is anchored to the current topology
    /// and invalidates on the next topology change.
    pub fn register_manual_binding(
        &mut self,
        target: &TxObservation,
        label: &str,
    ) -> Result<TxId, IdentityError> {
        let result = self
            .resolver
            .register_manual_binding(target, &self.observations, label);
        if result.is_ok() {
            let _ = self.refresh_topology(true);
        }
        result
    }

    /// Revoke the manual binding for a receiver slot. Returns whether a
    /// binding was removed and any events caused by the resulting attribution
    /// change.
    pub fn revoke_manual_binding(
        &mut self,
        rx_instance_id: &str,
        slot: TxSlot,
    ) -> (bool, Vec<EngineEvent>) {
        let removed = self.resolver.revoke_manual_binding(rx_instance_id, slot);
        if !removed {
            return (false, Vec::new());
        }
        let events = self.refresh_topology(true);
        (true, events)
    }

    /// Revoke every manual binding. Returns how many were removed and any
    /// events caused by the resulting attribution changes.
    pub fn revoke_all_manual_bindings(&mut self) -> (usize, Vec<EngineEvent>) {
        let count = self.resolver.manual_binding_count();
        if count == 0 {
            return (0, Vec::new());
        }
        self.resolver.revoke_all_manual_bindings();
        let events = self.refresh_topology(true);
        (count, events)
    }

    /// Register an explicit receiver-level manual binding for zero-driver
    /// HID-only operation.
    ///
    /// This is only allowed while exactly one receiver is connected and no
    /// transmitter observation exists for it; otherwise the request is
    /// refused (fail-closed). The binding is revoked on any topology change,
    /// unplug, sleep resume, explicit clear, or as soon as real transmitter
    /// observations arrive.
    pub fn register_rx_manual_binding(
        &mut self,
        rx_instance_id: &str,
        label: &str,
    ) -> Result<TxId, String> {
        if receiver_requires_hid_consent(rx_instance_id) {
            return Err("この DJI 互換受信機では、下ボタンを押して許可してください".to_string());
        }
        if self.connected_rx.len() != 1 || !self.connected_rx.contains(rx_instance_id) {
            return Err(format!(
                "受信機（RX）が1台だけ接続されている状態でのみ RX 単位の手動登録ができます（接続 RX 数: {}）",
                self.connected_rx.len()
            ));
        }
        if self
            .observations
            .iter()
            .any(|observation| observation.rx_instance_id == rx_instance_id)
        {
            return Err(
                "送信機(TX)の観測データを受信しているため、RX 単位の手動登録は不要です".to_string(),
            );
        }
        let label = label.trim();
        let label = if label.is_empty() {
            "HID単体RX"
        } else {
            label
        };
        let tx_id = TxId::ManualBinding(format!("{rx_instance_id}:{label}"));
        self.rx_manual_bindings
            .insert(rx_instance_id.to_string(), tx_id.clone());
        Ok(tx_id)
    }

    /// Return the receiver-level manual binding for `rx_instance_id`, if any.
    pub fn rx_manual_binding(&self, rx_instance_id: &str) -> Option<TxId> {
        self.rx_manual_bindings.get(rx_instance_id).cloned()
    }

    /// Revoke the receiver-level manual binding for `rx_instance_id`.
    ///
    /// Returns `(removed, events)`.
    pub fn revoke_rx_manual_binding(&mut self, rx_instance_id: &str) -> (bool, Vec<EngineEvent>) {
        let Some(tx_id) = self.rx_manual_bindings.remove(rx_instance_id) else {
            return (false, Vec::new());
        };
        let mut events = Vec::new();
        let cancelled = self.recognizer.on_tx_disconnected(&tx_id);
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::AttributionLost,
                count: cancelled,
            });
        }
        events.push(EngineEvent::ManualBindingsRevoked { count: 1 });
        (true, events)
    }

    fn clear_rx_manual_bindings(&mut self) -> usize {
        let count = self.rx_manual_bindings.len();
        self.rx_manual_bindings.clear();
        count
    }

    /// Describe how a receiver-level (slot-less) HID event would currently be
    /// attributed, without changing any state. Used for honest log output.
    pub fn probe_rx_attribution(&self, rx_instance_id: &str) -> TxAttribution {
        if !self.connected_rx.contains(rx_instance_id) {
            return TxAttribution::Unknown {
                reason: "receiver instance is not connected".to_string(),
            };
        }
        self.attribution_for_rx_level(rx_instance_id)
    }

    /// True only when a receiver-level button press arriving right now would
    /// be processed as a Skydive-mode action (fail-closed).
    ///
    /// The optional DJI volume-up suppression gate arms only while this is
    /// `true`: exactly one receiver connected, verified transmitter
    /// attribution, `TxMode::Skydive`, master switch enabled and the lower
    /// short-press capability verified. Normal-mode transmitters, ambiguous
    /// topologies and a disabled master switch always return `false`.
    pub fn skydive_volume_suppression_effective(&self) -> bool {
        if self.connected_rx.len() != 1 {
            return false;
        }
        let Some(rx_instance_id) = self.connected_rx.iter().next() else {
            return false;
        };
        let attribution = self.attribution_for_rx_level(rx_instance_id);
        let TxAttribution::Verified { tx_id, .. } = &attribution else {
            return false;
        };
        let mode = self.config.effective_mode(tx_id);
        self.gate
            .evaluate(
                &attribution,
                mode,
                &self.capabilities,
                &[Capability::LowerShortPress],
            )
            .is_allowed()
    }

    /// Let the gesture recognizer close expired double-tap windows.
    ///
    /// Also advances the engine clock, expires a pending press-to-consent
    /// request and enforces the PC-side listening time limit.
    pub fn tick(&mut self, now_ms: u64) -> Vec<EngineEvent> {
        self.clock_ms = self.clock_ms.max(now_ms);
        let outputs = self.recognizer.tick(now_ms);
        let mut events = Vec::new();
        self.dispatch_outputs(outputs, &mut events);
        if self
            .consent_pending
            .as_ref()
            .is_some_and(|pending| self.clock_ms >= pending.deadline_ms)
        {
            events.extend(self.end_pending_consent(ConsentCancelReason::TimedOut));
        }
        let max_listening_ms = self.config.max_listening_ms();
        if let Some(guard_event) =
            self.guard
                .check_max_duration(self.clock_ms, max_listening_ms, &mut self.target)
        {
            events.push(self.guard_event(guard_event));
        }
        events
    }

    /// Handle system resume from sleep.
    ///
    /// Every pending gesture is cancelled, all manual bindings are revoked,
    /// the current topology is discarded (adapters must re-report it before
    /// any button can act again) and the listening guard gets a chance to stop
    /// an app-owned session.
    pub fn on_sleep_resume(&mut self) -> Vec<EngineEvent> {
        let mut events = Vec::new();
        let cancelled = self.recognizer.on_sleep_resume();
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::SleepResume,
                count: cancelled,
            });
        }
        let revoked = self.resolver.manual_binding_count();
        self.resolver.revoke_all_manual_bindings();
        let revoked_rx = self.clear_rx_manual_bindings();
        let total_revoked = revoked + revoked_rx;
        if total_revoked > 0 {
            events.push(EngineEvent::ManualBindingsRevoked {
                count: total_revoked,
            });
        }
        self.observations_by_rx.clear();
        self.observations.clear();
        self.attributions.clear();
        self.verified_by_tx.clear();
        self.rx_serial.clear();
        self.audio_routing.clear();
        self.receiver_info.clear();
        self.telemetry_by_rx.clear();
        // Whatever is listening after a sleep is not taken to be a start
        // issued before it.
        self.start_unconfirmed = None;
        events.extend(self.end_pending_consent(ConsentCancelReason::SleepResume));
        let guard_event = self
            .guard
            .on_trigger(GuardTrigger::SystemResume, &mut self.target);
        events.push(self.guard_event(guard_event));
        events
    }

    /// Handle system suspend (before sleep): cancel every pending gesture so
    /// that a buffered button press can never fire after resume. The topology
    /// is deliberately kept: the resume notification performs the full
    /// re-observation and Listen-Guard stop attempt.
    pub fn on_system_suspend(&mut self) -> Vec<EngineEvent> {
        let cancelled = self.recognizer.cancel_all(CancelReason::SleepResume);
        let mut events = Vec::new();
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::SleepResume,
                count: cancelled,
            });
        }
        events.extend(self.end_pending_consent(ConsentCancelReason::SleepResume));
        events
    }

    /// Handle application exit: cancel every gesture and give the listening
    /// guard a chance to stop an app-owned session.
    pub fn on_app_exit(&mut self) -> Vec<EngineEvent> {
        let mut events = Vec::new();
        let cancelled = self.recognizer.cancel_all(CancelReason::AppExit);
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::AppExit,
                count: cancelled,
            });
        }
        events.extend(self.end_pending_consent(ConsentCancelReason::AppExit));
        let guard_event = self
            .guard
            .on_trigger(GuardTrigger::AppExit, &mut self.target);
        events.push(self.guard_event(guard_event));
        events
    }

    /// Reconcile the listening guard with the target's current state (for
    /// example when the user stops listening manually).
    pub fn sync_listening_state(&mut self) -> Option<EngineEvent> {
        let event = self.guard.sync_with_state(&self.target)?;
        // Listening is confirmed off, so no stop is outstanding any more.
        self.stop_unconfirmed = false;
        Some(EngineEvent::Guard(event))
    }

    /// Reconcile the listening guard with a listening state the caller has
    /// already observed (for example the periodic UI observation), without
    /// observing the target again.
    ///
    /// When listening is confirmed off, an app-owned session is released (so
    /// the time limit can never stop a session the user later starts by hand)
    /// and an outstanding "stop not confirmed" alert is cleared.
    ///
    /// A start that was issued but not confirmed in time
    /// ([`TargetResult::Unconfirmed`]) is completed here: when listening is
    /// observed on within [`LATE_START_CONFIRM_MS`] of that press, the guard
    /// takes ownership from the time of the press (so the time limit and the
    /// stop at exit cover the session) and
    /// [`EngineEvent::ListeningStartConfirmedLate`] is returned. Listening
    /// that turns on later than that is not taken to be this app's.
    pub fn note_listening_observed(&mut self, listening: ListeningState) -> Option<EngineEvent> {
        if listening == ListeningState::Off {
            self.stop_unconfirmed = false;
        }
        if let Some((tx_id, pressed_at_ms)) = self.start_unconfirmed.clone() {
            let in_time = self.clock_ms.saturating_sub(pressed_at_ms) <= LATE_START_CONFIRM_MS;
            if !in_time {
                self.start_unconfirmed = None;
            } else if listening == ListeningState::On {
                self.start_unconfirmed = None;
                self.guard
                    .note_listening_started_at(tx_id.clone(), pressed_at_ms);
                self.stop_unconfirmed = false;
                return Some(EngineEvent::ListeningStartConfirmedLate {
                    tx_id,
                    feedback: PressFeedback::done(LISTENING_STARTED_MESSAGE_JA),
                });
            }
        }
        self.guard
            .sync_with_listening(listening)
            .map(EngineEvent::Guard)
    }

    /// Whether a listening start is still waiting to be observed (issued,
    /// not confirmed in time, and [`LATE_START_CONFIRM_MS`] not over yet).
    pub fn start_awaiting_confirmation(&self) -> bool {
        self.start_unconfirmed
            .as_ref()
            .is_some_and(|(_, pressed_at_ms)| {
                self.clock_ms.saturating_sub(*pressed_at_ms) <= LATE_START_CONFIRM_MS
            })
    }

    /// Send the only allowed request command, DUML v2 Get version, to a
    /// connected receiver through the adapter.
    pub fn request_receiver_version(&mut self, rx_instance_id: &str, seq: u16) -> Vec<EngineEvent> {
        if !self.connected_rx.contains(rx_instance_id) {
            return vec![EngineEvent::AdapterError {
                message: format!(
                    "cannot request receiver version: receiver {rx_instance_id} is not connected"
                ),
            }];
        }
        let frame = build_get_version_v2(seq);
        match self.adapter.transmit(&frame) {
            Ok(()) => vec![EngineEvent::VersionRequestSent {
                rx_instance_id: rx_instance_id.to_string(),
                seq,
            }],
            Err(error) => vec![EngineEvent::AdapterError {
                message: error.to_string(),
            }],
        }
    }

    /// Process one raw button event.
    pub fn handle_button(&mut self, raw: RawButtonEvent) -> Vec<EngineEvent> {
        let mut events = Vec::new();
        if let Some(consent_events) = self.try_consume_consent_press(&raw) {
            return consent_events;
        }
        if let Some((rx_instance_id, until_ms)) = &self.consent_settle {
            if raw.timestamp_ms >= *until_ms {
                self.consent_settle = None;
            } else if raw.button == ButtonKind::LowerLink && raw.rx_instance_id == *rx_instance_id {
                events.push(EngineEvent::ButtonIgnored {
                    rx_instance_id: raw.rx_instance_id.clone(),
                    button: raw.button,
                    action: raw.action,
                    feedback: PressFeedback::nothing_done(NoActionReason::ConsentJustGranted),
                });
                return events;
            }
        }
        let attribution = self.attribution_for_raw(&raw);
        let normalized = NormalizedButtonEvent {
            rx_instance_id: raw.rx_instance_id.clone(),
            attribution: attribution.clone(),
            button: raw.button,
            action: raw.action,
            timestamp_ms: raw.timestamp_ms,
            evidence: raw.evidence,
        };

        if !raw.button.can_trigger_ai() {
            // Upper power/record and unknown buttons never trigger AI actions
            // and never pass through the mode gate.
            let outputs = self.recognizer.handle_event(&normalized);
            events.push(EngineEvent::ButtonIgnored {
                rx_instance_id: raw.rx_instance_id.clone(),
                button: raw.button,
                action: raw.action,
                feedback: PressFeedback::nothing_done(NoActionReason::UnsupportedButton),
            });
            self.dispatch_outputs(outputs, &mut events);
            return events;
        }

        let mode = match &attribution {
            TxAttribution::Verified { tx_id, .. } => self.config.effective_mode(tx_id),
            _ => TxMode::Normal,
        };
        let required = [Capability::LowerShortPress];
        match self
            .gate
            .evaluate(&attribution, mode, &self.capabilities, &required)
        {
            GateDecision::Allowed { .. } => {
                let outputs = self.recognizer.handle_event(&normalized);
                self.dispatch_outputs(outputs, &mut events);
            }
            GateDecision::Denied(denial) => {
                // An unverified attribution still cancels pending gestures for
                // the receiver instance inside the recognizer. For verified
                // events the gate refused (Normal mode, capability) we only
                // advance time, so the refused event can never arm a gesture.
                let outputs = if attribution.is_verified() {
                    self.recognizer.expire_before(raw.timestamp_ms)
                } else {
                    self.recognizer.handle_event(&normalized)
                };
                let reason = self.no_action_reason_for(denial, &raw.rx_instance_id);
                events.push(EngineEvent::GateDenied {
                    rx_instance_id: raw.rx_instance_id.clone(),
                    button: raw.button,
                    action: raw.action,
                    denial,
                    feedback: PressFeedback::nothing_done(reason),
                });
                self.dispatch_outputs(outputs, &mut events);
            }
        }
        events
    }

    fn on_receiver_connected(
        &mut self,
        rx_instance_id: String,
        rx_serial: Option<String>,
    ) -> Vec<EngineEvent> {
        let mut events = Vec::new();
        // Any receiver connect (reconnect or a second receiver) invalidates
        // receiver-level manual bindings: the user must confirm again.
        let revoked = self.clear_rx_manual_bindings();
        if revoked > 0 {
            let cancelled = self.recognizer.cancel_all(CancelReason::AttributionLost);
            if cancelled > 0 {
                events.push(EngineEvent::GestureCancelled {
                    reason: CancelReason::AttributionLost,
                    count: cancelled,
                });
            }
            events.push(EngineEvent::ManualBindingsRevoked { count: revoked });
        }
        // The set of receivers changed while a consent press was awaited.
        events.extend(self.end_pending_consent(ConsentCancelReason::TopologyChanged));
        self.telemetry_by_rx.remove(&rx_instance_id);
        self.connected_rx.insert(rx_instance_id.clone());
        events.extend(self.refresh_short_press_capability());
        if let Some(serial) = rx_serial {
            self.rx_serial.insert(rx_instance_id.clone(), Some(serial));
        } else {
            self.rx_serial.remove(&rx_instance_id);
        }
        self.observations_by_rx
            .insert(rx_instance_id.clone(), Vec::new());
        self.audio_routing.remove(&rx_instance_id);
        self.receiver_info.remove(&rx_instance_id);
        // If this instance was reconnected without an explicit disconnect,
        // the old topology disappears and verified transmitters are lost.
        events.extend(self.refresh_topology(true));
        events.push(EngineEvent::ReceiverConnected { rx_instance_id });
        events
    }

    fn on_receiver_disconnected(&mut self, rx_instance_id: &str) -> Vec<EngineEvent> {
        let mut events = Vec::new();
        let cancelled = self.recognizer.on_rx_unplugged(rx_instance_id);
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::RxUnplugged,
                count: cancelled,
            });
        }
        let removed_binding = self.rx_manual_bindings.remove(rx_instance_id);
        if let Some(tx_id) = &removed_binding {
            let pending = self.recognizer.on_tx_disconnected(tx_id);
            if pending > 0 {
                events.push(EngineEvent::GestureCancelled {
                    reason: CancelReason::AttributionLost,
                    count: pending,
                });
            }
            events.push(EngineEvent::ManualBindingsRevoked { count: 1 });
        }
        events.extend(self.end_pending_consent(ConsentCancelReason::TopologyChanged));
        self.telemetry_by_rx.remove(rx_instance_id);
        self.connected_rx.remove(rx_instance_id);
        events.extend(self.refresh_short_press_capability());
        self.observations_by_rx.remove(rx_instance_id);
        self.rx_serial.remove(rx_instance_id);
        self.audio_routing.remove(rx_instance_id);
        self.receiver_info.remove(rx_instance_id);
        self.resolver.on_rx_disconnected(rx_instance_id);
        // Cancel any remaining pending gesture for transmitters that were
        // verified on this receiver, but do not emit a second guard trigger:
        // the disconnect trigger below already covers the app-owned session.
        events.extend(self.refresh_topology(false));
        let guard_event = self
            .guard
            .on_trigger(GuardTrigger::RxDisconnected, &mut self.target);
        events.push(self.guard_event(guard_event));
        events.push(EngineEvent::ReceiverDisconnected {
            rx_instance_id: rx_instance_id.to_string(),
        });
        events
    }

    fn on_transmitter_snapshot(
        &mut self,
        rx_instance_id: String,
        rx_serial: Option<String>,
        observations: Vec<TxObservation>,
    ) -> Vec<EngineEvent> {
        let added_receiver = self.connected_rx.insert(rx_instance_id.clone());
        let mut events = Vec::new();
        if added_receiver {
            events.extend(self.refresh_short_press_capability());
        }
        let rx_serial =
            rx_serial.or_else(|| self.rx_serial.get(&rx_instance_id).cloned().flatten());
        if rx_serial.is_some() {
            self.rx_serial
                .insert(rx_instance_id.clone(), rx_serial.clone());
        }
        let normalized: Vec<TxObservation> = observations
            .into_iter()
            .map(|mut observation| {
                observation.rx_instance_id = rx_instance_id.clone();
                if observation.rx_serial.is_none() {
                    observation.rx_serial = rx_serial.clone();
                }
                observation
            })
            .collect();
        // Telemetry of a slot that is no longer connected must not linger.
        if let Some(telemetry) = self.telemetry_by_rx.get_mut(&rx_instance_id) {
            telemetry.retain(|slot, _| normalized.iter().any(|obs| obs.slot == *slot));
        }
        self.observations_by_rx.insert(rx_instance_id, normalized);
        events.extend(self.refresh_topology(true));
        events
    }

    fn on_transmitter_telemetry(
        &mut self,
        rx_instance_id: String,
        telemetry: Vec<TxTelemetry>,
    ) -> Vec<EngineEvent> {
        if !self.connected_rx.contains(&rx_instance_id) {
            return Vec::new();
        }
        let next: BTreeMap<TxSlot, TxTelemetry> = telemetry
            .into_iter()
            .map(|entry| (entry.slot, entry))
            .collect();
        if self.telemetry_by_rx.get(&rx_instance_id) == Some(&next) {
            return Vec::new();
        }
        let telemetry: Vec<TxTelemetry> = next.values().copied().collect();
        self.telemetry_by_rx.insert(rx_instance_id.clone(), next);
        vec![EngineEvent::TxTelemetry {
            rx_instance_id,
            telemetry,
        }]
    }

    fn refresh_topology(&mut self, trigger_guard: bool) -> Vec<EngineEvent> {
        let new_observations: Vec<TxObservation> = self
            .observations_by_rx
            .values()
            .flat_map(|observations| observations.iter().cloned())
            .collect();
        let new_attributions = self.resolver.resolve_all(&new_observations);
        let old_verified = std::mem::take(&mut self.verified_by_tx);
        let mut new_verified = BTreeMap::new();
        for (observation, attribution) in new_observations.iter().zip(&new_attributions) {
            if let TxAttribution::Verified { tx_id, .. } = attribution {
                new_verified.insert(
                    tx_id.clone(),
                    (observation.rx_instance_id.clone(), observation.slot),
                );
            }
        }
        self.observations = new_observations;
        self.attributions = new_attributions;

        let mut events = Vec::new();
        // Once real transmitter observations exist for a receiver, any
        // receiver-level manual binding for it is superseded and revoked.
        let rx_with_observations: Vec<String> = self
            .observations
            .iter()
            .map(|observation| observation.rx_instance_id.clone())
            .collect();
        let mut revoked_bindings = 0usize;
        for rx_instance_id in &rx_with_observations {
            if let Some(tx_id) = self.rx_manual_bindings.remove(rx_instance_id) {
                revoked_bindings += 1;
                let cancelled = self.recognizer.on_tx_disconnected(&tx_id);
                if cancelled > 0 {
                    events.push(EngineEvent::GestureCancelled {
                        reason: CancelReason::AttributionLost,
                        count: cancelled,
                    });
                }
            }
        }
        if revoked_bindings > 0 {
            events.push(EngineEvent::ManualBindingsRevoked {
                count: revoked_bindings,
            });
        }
        // The receiver-scope identity (persistent consent) applies only while
        // no transmitter is observed. The consent record itself is kept; only
        // gestures and a listening session started under that identity end,
        // because its button press could no longer stop the session.
        for rx_instance_id in &rx_with_observations {
            let Some(scope) = TxId::receiver_scope(rx_instance_id) else {
                continue;
            };
            let cancelled = self.recognizer.on_tx_disconnected(&scope);
            if cancelled > 0 {
                events.push(EngineEvent::GestureCancelled {
                    reason: CancelReason::AttributionLost,
                    count: cancelled,
                });
            }
            if trigger_guard && self.guard.owned_by() == Some(&scope) {
                let guard_event = self
                    .guard
                    .on_trigger(GuardTrigger::AttributionChanged, &mut self.target);
                events.push(self.guard_event(guard_event));
            }
        }
        for tx_id in old_verified.keys() {
            if new_verified.contains_key(tx_id) {
                continue;
            }
            let cancelled = self.recognizer.on_tx_disconnected(tx_id);
            if cancelled > 0 {
                events.push(EngineEvent::GestureCancelled {
                    reason: CancelReason::TxDisconnected,
                    count: cancelled,
                });
            }
            if trigger_guard && self.guard.owned_by() == Some(tx_id) {
                let guard_event = self
                    .guard
                    .on_trigger(GuardTrigger::TxDisconnected, &mut self.target);
                events.push(self.guard_event(guard_event));
            }
        }
        self.verified_by_tx = new_verified;
        events
    }

    fn attribution_for_raw(&self, raw: &RawButtonEvent) -> TxAttribution {
        if !self.connected_rx.contains(&raw.rx_instance_id) {
            return TxAttribution::Unknown {
                reason: "receiver instance is not connected".to_string(),
            };
        }
        if receiver_requires_hid_consent(&raw.rx_instance_id)
            && (raw.evidence != EventEvidence::Hid || raw.tx_slot.is_some())
        {
            return TxAttribution::Unknown {
                reason: "DJI 互換受信機では RX 単位の HID 入力だけを使用します".to_string(),
            };
        }
        let Some(slot) = raw.tx_slot else {
            // HID COL01 events are receiver-level: they carry no transmitter
            // slot. Apply the fail-closed attribution rules instead.
            return self.attribution_for_rx_level(&raw.rx_instance_id);
        };
        match self
            .observations
            .iter()
            .find(|obs| obs.rx_instance_id == raw.rx_instance_id && obs.slot == slot)
        {
            Some(observation) => self.resolver.resolve(observation, &self.observations),
            None => TxAttribution::Unknown {
                reason: format!(
                    "no transmitter observation for receiver {} slot {}",
                    raw.rx_instance_id,
                    slot_name(slot)
                ),
            },
        }
    }

    /// Fail-closed attribution for receiver-level (slot-less) HID events.
    ///
    /// * Exactly one receiver and exactly one verified transmitter with a
    ///   full-length (14 character) hardware serial -> `Verified(HardwareSerial)`.
    /// * Zero transmitter observations and a persistent receiver consent ->
    ///   `Verified(ReceiverScope)` (whether it may act is the consent switch).
    /// * Zero transmitter observations -> explicit receiver-level manual
    ///   binding, if present -> `Verified(ManualBinding)`.
    /// * Anything else (no observation and no binding, several transmitters,
    ///   several receivers, ambiguous resolver result, short serial) ->
    ///   `Ambiguous`.
    fn attribution_for_rx_level(&self, rx_instance_id: &str) -> TxAttribution {
        if self.connected_rx.len() != 1 || !self.connected_rx.contains(rx_instance_id) {
            return TxAttribution::Ambiguous {
                reason: format!(
                    "受信機（RX）が {} 台接続されているため、TX を特定できず無効化しました",
                    self.connected_rx.len()
                ),
            };
        }
        if self.observations.is_empty() {
            // Persistent receiver consent: the press is attributed to the
            // receiver scope without claiming a transmitter identity. Whether
            // it may act is decided by the consent switch (the mode gate sees
            // it through `AppConfig::effective_mode`).
            if self.config.receiver_consent(rx_instance_id).is_some() {
                if let Some(tx_id) = TxId::receiver_scope(rx_instance_id) {
                    return TxAttribution::Verified {
                        tx_id,
                        reason:
                            "受信機単位の許可（同じ受信機につながった全マイクの下ボタンが対象）"
                                .to_string(),
                    };
                }
            }
            if receiver_requires_hid_consent(rx_instance_id) {
                return TxAttribution::Unknown {
                    reason: "DJI 互換受信機の下ボタン操作は未許可です".to_string(),
                };
            }
            return match self.rx_manual_bindings.get(rx_instance_id) {
                Some(tx_id) => TxAttribution::Verified {
                    tx_id: tx_id.clone(),
                    reason: "ゼロドライバ HID 単体運用の RX 単位手動登録".to_string(),
                },
                None => TxAttribution::Ambiguous {
                    reason: "送信機(TX)の観測がなく、HID 単体運用の手動登録もありません（無効化しました）"
                        .to_string(),
                },
            };
        }
        if receiver_requires_hid_consent(rx_instance_id) {
            return TxAttribution::Ambiguous {
                reason: "送信機を観測しているため DJI 互換受信機の RX 単位の操作を抑止しました"
                    .to_string(),
            };
        }
        if self.observations.len() > 1 {
            return TxAttribution::Ambiguous {
                reason: format!(
                    "送信機(TX)が {} 台接続されているため、TX 別根拠のない RX 単位の HID イベントは無効化しました",
                    self.observations.len()
                ),
            };
        }
        let observation = &self.observations[0];
        if observation.rx_instance_id != rx_instance_id {
            return TxAttribution::Ambiguous {
                reason: "接続中の RX と送信機(TX)観測の RX が一致しないため無効化しました"
                    .to_string(),
            };
        }
        match self.resolver.resolve(observation, &self.observations) {
            TxAttribution::Verified {
                tx_id: TxId::HardwareSerial(serial),
                reason,
            } if serial.chars().count() == MAX_SERIAL_LEN => TxAttribution::Verified {
                tx_id: TxId::HardwareSerial(serial),
                reason,
            },
            TxAttribution::Verified { tx_id, reason } => match tx_id {
                TxId::ManualBinding(_) | TxId::ReceiverScope(_) => {
                    TxAttribution::Verified { tx_id, reason }
                }
                other => TxAttribution::Ambiguous {
                    reason: format!(
                        "TX の個体IDを 14 文字シリアルとして確認できないため無効化しました: {other:?}"
                    ),
                },
            },
            other => other,
        }
    }

    fn current_attribution_for_tx(
        &self,
        rx_instance_id: &str,
        tx_id: &TxId,
    ) -> Option<TxAttribution> {
        if receiver_requires_hid_consent(rx_instance_id) {
            let attribution = self.attribution_for_rx_level(rx_instance_id);
            return (attribution.tx_id() == Some(tx_id)).then_some(attribution);
        }
        for observation in &self.observations {
            if observation.rx_instance_id != rx_instance_id {
                continue;
            }
            let attribution = self.resolver.resolve(observation, &self.observations);
            if let TxAttribution::Verified {
                tx_id: verified_tx, ..
            } = &attribution
            {
                if verified_tx == tx_id {
                    return Some(attribution);
                }
            }
        }
        // Receiver-level events attributed through a receiver-level manual
        // binding have no observation to look up; verify against the same
        // fail-closed helper used for the incoming event.
        match self.attribution_for_rx_level(rx_instance_id) {
            attribution @ TxAttribution::Verified { .. } => {
                if attribution.tx_id() == Some(tx_id) {
                    Some(attribution)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn dispatch_outputs(&mut self, outputs: Vec<GestureOutput>, events: &mut Vec<EngineEvent>) {
        for output in outputs {
            let required: Vec<Capability> = match output.source {
                GestureSource::SinglePress => vec![Capability::LowerShortPress],
                GestureSource::DoublePress => {
                    vec![Capability::LowerShortPress, Capability::LowerDoublePress]
                }
            };
            let (outcome, feedback) = match self
                .current_attribution_for_tx(&output.rx_instance_id, &output.tx_id)
            {
                None => (
                    ActionOutcome::Skipped(
                        "transmitter attribution is no longer verified".to_string(),
                    ),
                    PressFeedback::nothing_done(NoActionReason::AttributionLost),
                ),
                Some(attribution) => {
                    let mode = self.config.effective_mode(&output.tx_id);
                    match self
                        .gate
                        .evaluate(&attribution, mode, &self.capabilities, &required)
                    {
                        GateDecision::Allowed { .. } => {
                            self.execute_action(output.action, &output.tx_id)
                        }
                        GateDecision::Denied(denial) => {
                            let reason = self.no_action_reason_for(denial, &output.rx_instance_id);
                            (
                                ActionOutcome::Skipped(format!("mode gate denied: {denial}")),
                                PressFeedback::nothing_done(reason),
                            )
                        }
                    }
                }
            };
            events.push(EngineEvent::Action {
                action: output.action,
                source: output.source,
                tx_id: output.tx_id,
                rx_instance_id: output.rx_instance_id,
                at_ms: output.at_ms,
                outcome,
                feedback,
            });
        }
    }

    /// Run one AI action and say what to tell the user about it.
    ///
    /// A single press follows [`plan_single_press`], the same decision table
    /// the user-facing status is worded from.
    fn execute_action(&mut self, action: AiAction, tx_id: &TxId) -> (ActionOutcome, PressFeedback) {
        // A new press supersedes a start that is still waiting to be seen.
        self.start_unconfirmed = None;
        match action {
            AiAction::ToggleSkydiveListening => {
                let state = self.target.state();
                let plan = plan_single_press(
                    self.target.listening_state(state),
                    self.target.is_task_running(state),
                    self.config.smart_single_press,
                );
                match plan {
                    // スマート1回押し: タスク実行中の下側単押しは「Stop Skydive」で
                    // 安全に停止する。
                    PressPlan::StopTask => self.run_stop_task(),
                    PressPlan::StartListening => match self.target.start_listening() {
                        TargetResult::Confirmed => {
                            self.guard
                                .note_listening_started_at(tx_id.clone(), self.clock_ms);
                            self.stop_unconfirmed = false;
                            (
                                ActionOutcome::ListeningStarted,
                                PressFeedback::done(LISTENING_STARTED_MESSAGE_JA),
                            )
                        }
                        TargetResult::Unconfirmed(detail) => {
                            // The start was issued. If listening is observed
                            // on soon, it is this start (see
                            // `note_listening_observed`).
                            self.start_unconfirmed = Some((tx_id.clone(), self.clock_ms));
                            (
                                ActionOutcome::Unconfirmed(detail),
                                PressFeedback::warning(
                                    "Skydive の聞き取り開始を確認できませんでした。Skydive の画面を確認してください",
                                ),
                            )
                        }
                        // The target refused before doing anything: say so,
                        // with a reason (the caller may narrow it down).
                        TargetResult::Rejected(detail) => (
                            ActionOutcome::Unconfirmed(format!("rejected: {detail}")),
                            PressFeedback::nothing_done(NoActionReason::TargetRefused),
                        ),
                    },
                    PressPlan::StopListening => match self.target.stop_listening() {
                        TargetResult::Confirmed => {
                            self.guard.note_listening_stopped();
                            self.stop_unconfirmed = false;
                            (
                                ActionOutcome::ListeningStopped,
                                PressFeedback::done("Skydive の聞き取りを止めました"),
                            )
                        }
                        TargetResult::Unconfirmed(detail) => {
                            // The stop was issued but listening may still be
                            // on: this is the usage-quota alert.
                            self.stop_unconfirmed = true;
                            (
                                ActionOutcome::Unconfirmed(detail),
                                PressFeedback::warning(
                                    "Skydive の聞き取り停止を確認できませんでした。Skydive の画面を確認してください",
                                ),
                            )
                        }
                        // The target refused before doing anything: say so,
                        // with a reason (the caller may narrow it down).
                        TargetResult::Rejected(detail) => (
                            ActionOutcome::Unconfirmed(format!("rejected: {detail}")),
                            PressFeedback::nothing_done(NoActionReason::TargetRefused),
                        ),
                    },
                    // Unknown は必ず無操作（推測しない）。
                    PressPlan::Nothing(reason) => (
                        ActionOutcome::Skipped(
                            "Skydive listening state is unknown; toggle not attempted".to_string(),
                        ),
                        PressFeedback::nothing_done(reason),
                    ),
                }
            }
            AiAction::StopSkydiveTask => {
                let state = self.target.state();
                if self.target.is_task_running(state) {
                    self.run_stop_task()
                } else {
                    (
                        ActionOutcome::Skipped(
                            "no Skydive task is running; task stop not attempted".to_string(),
                        ),
                        PressFeedback::nothing_done(NoActionReason::NoTaskRunning),
                    )
                }
            }
        }
    }

    fn run_stop_task(&mut self) -> (ActionOutcome, PressFeedback) {
        match self.target.stop_task() {
            TargetResult::Confirmed => (
                ActionOutcome::TaskStopped,
                PressFeedback::done("Skydive の作業を止めました"),
            ),
            TargetResult::Unconfirmed(detail) => (
                ActionOutcome::Unconfirmed(detail),
                PressFeedback::warning(
                    "Skydive の作業停止を確認できませんでした。Skydive の画面を確認してください",
                ),
            ),
            TargetResult::Rejected(detail) => (
                ActionOutcome::Unconfirmed(format!("rejected: {detail}")),
                PressFeedback::nothing_done(NoActionReason::TargetRefused),
            ),
        }
    }

    // -----------------------------------------------------------------
    // Receiver consent, telemetry, status
    // -----------------------------------------------------------------

    /// Wrap a guard event and keep the "stop not confirmed" alert in step
    /// with it.
    fn guard_event(&mut self, event: GuardEvent) -> EngineEvent {
        match &event {
            GuardEvent::StopUnconfirmed { .. } => self.stop_unconfirmed = true,
            GuardEvent::StopConfirmed { .. } => self.stop_unconfirmed = false,
            // A no-op says nothing certain about listening; the alert stays
            // until listening is observed off or the user acknowledges it.
            GuardEvent::NoOp { .. } => {}
        }
        EngineEvent::Guard(event)
    }

    /// Typed reason for a refused press, from the gate denial and the
    /// current receiver topology.
    fn no_action_reason_for(&self, denial: GateDenial, rx_instance_id: &str) -> NoActionReason {
        match denial {
            GateDenial::MasterDisabled => NoActionReason::Paused,
            GateDenial::ModeIsNormal => NoActionReason::ButtonControlOff,
            GateDenial::CapabilityNotVerified(_) => NoActionReason::CapabilityUnverified,
            GateDenial::AttributionNotVerified => {
                if self.connected_rx.len() > 1 {
                    NoActionReason::MultipleReceivers
                } else if self
                    .observations
                    .iter()
                    .any(|observation| observation.rx_instance_id == rx_instance_id)
                {
                    NoActionReason::AmbiguousTransmitter
                } else {
                    NoActionReason::NeedsConsent
                }
            }
        }
    }

    /// The single connected receiver, when exactly one is connected.
    pub fn sole_receiver(&self) -> Option<&str> {
        if self.connected_rx.len() == 1 {
            self.connected_rx.iter().next().map(String::as_str)
        } else {
            None
        }
    }

    /// Number of connected receivers.
    pub fn connected_receiver_count(&self) -> usize {
        self.connected_rx.len()
    }

    /// Whether a lower-button press arriving right now could be acted on,
    /// judged from the receiver side only (master switch, receiver count,
    /// consent / attribution, capability). The Skydive state is not looked
    /// at; combine with it through
    /// [`smb_core::status::derive_bridge_status`].
    pub fn press_readiness(&self) -> PressReadiness {
        if self.consent_pending.is_some() {
            return PressReadiness::ConsentPending;
        }
        if !self.gate.is_master_enabled() {
            return PressReadiness::Paused;
        }
        let Some(rx_instance_id) = self.sole_receiver() else {
            return if self.connected_rx.is_empty() {
                PressReadiness::NoReceiver
            } else {
                PressReadiness::MultipleReceivers
            };
        };
        let attribution = self.attribution_for_rx_level(rx_instance_id);
        let mode = match &attribution {
            TxAttribution::Verified { tx_id, .. } => self.config.effective_mode(tx_id),
            _ => TxMode::Normal,
        };
        match self.gate.evaluate(
            &attribution,
            mode,
            &self.capabilities,
            &[Capability::LowerShortPress],
        ) {
            GateDecision::Allowed { .. } => PressReadiness::Ready,
            GateDecision::Denied(denial) => {
                match self.no_action_reason_for(denial, rx_instance_id) {
                    NoActionReason::Paused => PressReadiness::Paused,
                    NoActionReason::ButtonControlOff => PressReadiness::ButtonControlOff,
                    NoActionReason::CapabilityUnverified => PressReadiness::CapabilityUnverified,
                    NoActionReason::MultipleReceivers => PressReadiness::MultipleReceivers,
                    NoActionReason::NeedsConsent => PressReadiness::NeedsConsent,
                    _ => PressReadiness::AmbiguousTransmitter,
                }
            }
        }
    }

    /// Whether a listening stop was requested (by a press or by the listening
    /// guard) and could not be confirmed. Cleared when a stop is confirmed,
    /// when listening is observed off, or by
    /// [`BridgeEngine::acknowledge_stop_unconfirmed`].
    pub fn stop_unconfirmed(&self) -> bool {
        self.stop_unconfirmed
    }

    /// The user acknowledged the "stop not confirmed" alert.
    pub fn acknowledge_stop_unconfirmed(&mut self) {
        self.stop_unconfirmed = false;
    }

    /// Milliseconds until the listening time limit ends the app-owned
    /// session, or `None` when no timed session is owned or the limit is
    /// disabled. `Some(0)` means the limit has been reached.
    pub fn listening_time_remaining_ms(&self) -> Option<u64> {
        let limit = self.config.max_listening_ms()?;
        let elapsed = self.guard.owned_elapsed_ms(self.clock_ms)?;
        Some(limit.saturating_sub(elapsed))
    }

    /// Set the PC-side listening time limit in minutes (`None` or `Some(0)`
    /// disables it). Applies to the running session too.
    pub fn set_max_listening_minutes(&mut self, minutes: Option<u32>) {
        self.config.set_max_listening_minutes(minutes);
    }

    /// Latest telemetry of one transmitter slot, if the receiver reported
    /// any (requires passive Bulk access; HID alone carries none).
    pub fn tx_telemetry(&self, rx_instance_id: &str, slot: TxSlot) -> Option<&TxTelemetry> {
        self.telemetry_by_rx.get(rx_instance_id)?.get(&slot)
    }

    /// Latest telemetry of every slot of one receiver, in slot order.
    pub fn tx_telemetry_for_rx(&self, rx_instance_id: &str) -> Vec<TxTelemetry> {
        self.telemetry_by_rx
            .get(rx_instance_id)
            .map(|telemetry| telemetry.values().copied().collect())
            .unwrap_or_default()
    }

    /// The pending press-to-consent request, if one is waiting.
    pub fn press_to_consent_pending(&self) -> Option<&PendingConsent> {
        self.consent_pending.as_ref()
    }

    /// Whether the receiver has a consent record with button control on.
    pub fn receiver_button_control(&self, rx_instance_id: &str) -> bool {
        self.config.receiver_button_control(rx_instance_id)
    }

    /// Start waiting for the real lower-button press that grants persistent
    /// consent for the single connected receiver.
    ///
    /// Presses already queued in the adapter are processed normally first,
    /// so only a press made after this call can count. The request is refused
    /// ([`EngineEvent::PressToConsentRefused`]) unless exactly one receiver is
    /// connected, its short press is a verified capability and no individual
    /// transmitter is observed. It expires
    /// after [`PRESS_TO_CONSENT_TIMEOUT_MS`] and ends on any receiver
    /// connect/disconnect, on suspend/resume and on exit.
    ///
    /// `now_ms` is the engine clock (same as [`BridgeEngine::tick`]);
    /// `consent_unix_ms` is the wall-clock time stored with the consent.
    pub fn begin_press_to_consent(
        &mut self,
        now_ms: u64,
        consent_unix_ms: u64,
    ) -> Vec<EngineEvent> {
        self.clock_ms = self.clock_ms.max(now_ms);
        let mut events = self.poll();
        let refusal = if self.connected_rx.is_empty() {
            Some(ConsentRefusal::NoReceiver)
        } else if self.connected_rx.len() > 1 {
            Some(ConsentRefusal::MultipleReceivers)
        } else if !self.capabilities.is_verified(Capability::LowerShortPress) {
            Some(ConsentRefusal::CapabilityUnverified)
        } else if !self.observations.is_empty() {
            Some(ConsentRefusal::TransmittersVisible)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            events.push(EngineEvent::PressToConsentRefused { refusal });
            return events;
        }
        let Some(rx_instance_id) = self.sole_receiver().map(str::to_string) else {
            events.push(EngineEvent::PressToConsentRefused {
                refusal: ConsentRefusal::NoReceiver,
            });
            return events;
        };
        let deadline_ms = self.clock_ms.saturating_add(PRESS_TO_CONSENT_TIMEOUT_MS);
        self.consent_pending = Some(PendingConsent {
            rx_instance_id: rx_instance_id.clone(),
            deadline_ms,
            consent_unix_ms,
        });
        events.push(EngineEvent::PressToConsentStarted {
            rx_instance_id,
            deadline_ms,
        });
        events
    }

    /// Cancel a pending press-to-consent request (user action).
    pub fn cancel_press_to_consent(&mut self) -> Vec<EngineEvent> {
        self.end_pending_consent(ConsentCancelReason::UserCancelled)
    }

    fn end_pending_consent(&mut self, reason: ConsentCancelReason) -> Vec<EngineEvent> {
        if self.consent_pending.take().is_some() {
            vec![EngineEvent::PressToConsentCancelled { reason }]
        } else {
            Vec::new()
        }
    }

    /// If a consent press is awaited and `raw` is that press, grant the
    /// consent and return the events. The press never reaches the gesture
    /// recognizer, so it cannot run an action.
    fn try_consume_consent_press(&mut self, raw: &RawButtonEvent) -> Option<Vec<EngineEvent>> {
        let pending = self.consent_pending.as_ref()?;
        let is_consent_press = raw.button == ButtonKind::LowerLink
            && matches!(
                raw.action,
                RawButtonAction::ShortPress | RawButtonAction::Press
            )
            && raw.rx_instance_id == pending.rx_instance_id
            && (!receiver_requires_hid_consent(&raw.rx_instance_id)
                || (raw.evidence == EventEvidence::Hid && raw.tx_slot.is_none()));
        if !is_consent_press {
            return None;
        }
        // Re-check at press time: still exactly this one receiver, and still
        // no individually observed transmitter.
        if self.sole_receiver() != Some(raw.rx_instance_id.as_str())
            || !self.observations.is_empty()
        {
            return Some(self.end_pending_consent(ConsentCancelReason::TopologyChanged));
        }
        let pending = self.consent_pending.take()?;
        if !self
            .config
            .grant_receiver_consent(&pending.rx_instance_id, pending.consent_unix_ms)
        {
            return Some(vec![EngineEvent::PressToConsentCancelled {
                reason: ConsentCancelReason::TopologyChanged,
            }]);
        }
        self.consent_settle = Some((
            pending.rx_instance_id.clone(),
            raw.timestamp_ms.saturating_add(CONSENT_SETTLE_MS),
        ));
        Some(vec![EngineEvent::ReceiverConsentGranted {
            rx_instance_id: pending.rx_instance_id,
            feedback: PressFeedback::consent_granted(),
        }])
    }

    /// Switch a consented receiver's button control on or off (the
    /// user-facing "下ボタンで Skydive を操作" switch).
    ///
    /// `receiver` is a receiver instance id or consent key. Nothing happens
    /// for a receiver without a consent record: the switch can never create a
    /// consent. Switching off cancels pending gestures of that receiver and
    /// lets the listening guard stop a session it started.
    pub fn set_receiver_button_control(
        &mut self,
        receiver: &str,
        enabled: bool,
    ) -> Vec<EngineEvent> {
        let Some(receiver_key) = receiver_consent_key(receiver) else {
            return Vec::new();
        };
        let current = self
            .config
            .receiver_consents
            .get(&receiver_key)
            .map(|consent| consent.button_control);
        if current.is_none() || current == Some(enabled) {
            return Vec::new();
        }
        self.config
            .set_receiver_button_control(&receiver_key, enabled);
        let mut events = vec![EngineEvent::ReceiverButtonControlChanged {
            receiver_key: receiver_key.clone(),
            enabled,
        }];
        if !enabled {
            events.extend(self.release_receiver_scope(&receiver_key));
        }
        events
    }

    /// Remove a receiver's consent record (explicit user action). A new
    /// press-to-consent is needed before its button can act again.
    pub fn revoke_receiver_consent(&mut self, receiver: &str) -> Vec<EngineEvent> {
        let Some(receiver_key) = receiver_consent_key(receiver) else {
            return Vec::new();
        };
        if !self.config.revoke_receiver_consent(&receiver_key) {
            return Vec::new();
        }
        let mut events = vec![EngineEvent::ReceiverConsentRevoked {
            receiver_key: receiver_key.clone(),
        }];
        events.extend(self.release_receiver_scope(&receiver_key));
        events
    }

    /// Cancel pending gestures of a receiver scope and let the guard stop a
    /// listening session that scope started.
    fn release_receiver_scope(&mut self, receiver_key: &str) -> Vec<EngineEvent> {
        let tx_id = TxId::ReceiverScope(receiver_key.to_string());
        let mut events = Vec::new();
        let cancelled = self.recognizer.on_mode_changed(&tx_id);
        if cancelled > 0 {
            events.push(EngineEvent::GestureCancelled {
                reason: CancelReason::ModeChanged,
                count: cancelled,
            });
        }
        if self.guard.owned_by() == Some(&tx_id) {
            let guard_event = self
                .guard
                .on_trigger(GuardTrigger::ModeChanged, &mut self.target);
            events.push(self.guard_event(guard_event));
        }
        events
    }
}

fn slot_name(slot: TxSlot) -> &'static str {
    match slot {
        TxSlot::Tx1 => "TX1",
        TxSlot::Tx2 => "TX2",
    }
}
