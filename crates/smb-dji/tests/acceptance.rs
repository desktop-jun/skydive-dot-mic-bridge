//! Acceptance tests for the Skydive Mic Bridge (Phase B-1).
//!
//! Every test drives the public API only through mocks: [`MockReceiverAdapter`]
//! for the receiver and [`FakeTarget`] for the Skydive side. The scenarios
//! mirror section 7 of the implementation specification plus the safety
//! invariants of sections 1, 4 and 5.

use smb_core::capabilities::{Capability, SupportState};
use smb_core::config::AppConfig;
use smb_core::event::{ButtonKind, EventEvidence, RawButtonAction, RawButtonEvent};
use smb_core::gesture::{AiAction, CancelReason, GestureSource};
use smb_core::identity::{TxAttribution, TxId, TxObservation, TxSlot};
use smb_core::mode::{AudioRoutingStatus, GateDenial, TxMode};
use smb_core::safety::{is_forbidden_command_id, AllowedReadOnlyCommand, AllowlistedCommandFrame};
use smb_core::status::{
    derive_bridge_status, BridgeVisualState, FeedbackKind, NextPress, NoActionReason,
    PressReadiness, StatusFacts,
};
use smb_core::target::{
    ActionTarget, GuardEvent, GuardTrigger, ListeningState, SkydiveState, TargetResult,
    MAX_DURATION_RETRY_INTERVAL_MS,
};
use smb_core::telemetry::TxTelemetry;
use smb_dji::adapter::{AdapterEvent, MockReceiverAdapter};
use smb_dji::duml::{build_get_version_v2, ReceiverModel};
use smb_dji::engine::{
    ActionOutcome, BridgeEngine, ConsentCancelReason, ConsentRefusal, EngineEvent,
    CONSENT_SETTLE_MS, PRESS_TO_CONSENT_TIMEOUT_MS,
};

const IDENTITY_2TX: &str = "55 B8 04 CE 5A 02 00 03 00 5B 03 03 A8 00 01 00 00 00 00 12 01 00 00 02 52 58 30 30 30 30 30 30 30 30 30 30 30 31 04 00 00 00 00 06 41 31 42 32 43 33 06 00 00 00 00 0C 44 4A 49 20 4D 69 63 20 4D 69 6E 69 01 01 00 00 00 12 0A 00 01 03 54 58 31 30 30 30 30 30 30 30 30 30 30 31 04 01 00 00 00 06 44 34 45 35 46 36 06 01 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 01 02 00 00 00 12 0B 00 02 04 54 58 32 30 30 30 30 30 30 30 30 30 30 31 04 02 00 00 00 06 41 37 42 38 43 39 06 02 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 22 19";
const STATUS_2TX: &str = "55 76 04 A6 5A 02 00 00 00 5B 03 03 66 00 03 00 00 00 00 20 28 35 F4 00 00 00 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 03 00 00 00 52 00 00 00 02 01 00 00 00 1A 84 2B 04 30 00 78 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 02 02 00 00 00 1A 00 34 00 01 00 78 00 FA 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 08 47";
const VERRESP_DM203: &str = "55 2B 04 58 5A 02 00 01 80 00 01 00 01 44 4D 32 30 33 5F 52 58 00 00 00 00 00 00 00 00 10 05 19 63 0A 00 01 03 01 00 00 00 0E 88";
const VERRESP_DM303: &str = "55 2B 04 58 5A 02 00 01 80 00 01 00 01 44 4D 33 30 33 5F 52 58 00 00 00 00 00 00 00 00 10 05 19 63 0A 00 01 03 01 00 00 00 5E 45";
const UNKNOWN_PROTOCOL_FRAME: &str = "55 0E 04 66 5A 02 00 09 00 5B 05 03 67 C9";

/// Scriptable fake Skydive target.
#[derive(Debug, Clone)]
struct FakeTarget {
    state: SkydiveState,
    start_confirmed: bool,
    stop_confirmed: bool,
    stop_task_confirmed: bool,
    calls: Vec<&'static str>,
}

impl FakeTarget {
    fn new() -> Self {
        Self {
            state: SkydiveState::IdleNotListening,
            start_confirmed: true,
            stop_confirmed: true,
            stop_task_confirmed: true,
            calls: Vec::new(),
        }
    }

    fn with_state(state: SkydiveState) -> Self {
        Self {
            state,
            ..Self::new()
        }
    }
}

impl ActionTarget for FakeTarget {
    type State = SkydiveState;

    fn name(&self) -> &str {
        "fake-skydive"
    }

    fn state(&self) -> SkydiveState {
        self.state
    }

    fn listening_state(&self, state: SkydiveState) -> ListeningState {
        state.listening_state()
    }

    fn is_task_running(&self, state: SkydiveState) -> bool {
        state.is_task_running()
    }

    fn start_listening(&mut self) -> TargetResult {
        self.calls.push("start");
        if self.start_confirmed {
            self.state = SkydiveState::Listening;
            TargetResult::Confirmed
        } else {
            TargetResult::Unconfirmed("start was not confirmed".to_string())
        }
    }

    fn stop_listening(&mut self) -> TargetResult {
        self.calls.push("stop");
        if self.stop_confirmed {
            self.state = SkydiveState::IdleNotListening;
            TargetResult::Confirmed
        } else {
            TargetResult::Unconfirmed("stop was not confirmed".to_string())
        }
    }

    fn stop_task(&mut self) -> TargetResult {
        self.calls.push("stop_task");
        if self.stop_task_confirmed {
            self.state = SkydiveState::IdleNotListening;
            TargetResult::Confirmed
        } else {
            TargetResult::Unconfirmed("task stop was not confirmed".to_string())
        }
    }
}

type Engine = BridgeEngine<FakeTarget, MockReceiverAdapter>;

fn engine_with(target: FakeTarget) -> Engine {
    let config = AppConfig {
        master_enabled: true,
        ..AppConfig::default()
    };
    BridgeEngine::new(MockReceiverAdapter::new(), target, config)
}

fn default_engine() -> Engine {
    engine_with(FakeTarget::new())
}

fn serial_id(serial: &str) -> TxId {
    TxId::hardware_serial(serial).expect("test serial must be valid")
}

fn observation(
    rx: &str,
    rx_serial: Option<&str>,
    slot: TxSlot,
    tx_serial: Option<&str>,
) -> TxObservation {
    TxObservation {
        rx_instance_id: rx.to_string(),
        rx_serial: rx_serial.map(str::to_string),
        slot,
        tx_serial: tx_serial.map(str::to_string),
    }
}

fn raw_button(
    rx: &str,
    slot: Option<TxSlot>,
    button: ButtonKind,
    action: RawButtonAction,
    timestamp_ms: u64,
) -> RawButtonEvent {
    RawButtonEvent {
        rx_instance_id: rx.to_string(),
        tx_slot: slot,
        button,
        action,
        timestamp_ms,
        evidence: EventEvidence::Mock,
    }
}

fn lower_press(rx: &str, slot: TxSlot, timestamp_ms: u64) -> RawButtonEvent {
    raw_button(
        rx,
        Some(slot),
        ButtonKind::LowerLink,
        RawButtonAction::Press,
        timestamp_ms,
    )
}

fn lower_short(rx: &str, slot: TxSlot, timestamp_ms: u64) -> RawButtonEvent {
    raw_button(
        rx,
        Some(slot),
        ButtonKind::LowerLink,
        RawButtonAction::ShortPress,
        timestamp_ms,
    )
}

fn lower_long(rx: &str, slot: TxSlot, timestamp_ms: u64) -> RawButtonEvent {
    raw_button(
        rx,
        Some(slot),
        ButtonKind::LowerLink,
        RawButtonAction::LongPress,
        timestamp_ms,
    )
}

fn verify_short_and_double(engine: &mut Engine) {
    assert!(engine
        .set_capability(Capability::LowerShortPress, SupportState::Verified)
        .is_empty());
}

fn verify_double(engine: &mut Engine) {
    engine.set_capability(Capability::LowerDoublePress, SupportState::Verified);
}

fn connect_rx(engine: &mut Engine, rx: &str, rx_serial: Option<&str>) -> Vec<EngineEvent> {
    engine.adapter_mut().connect_receiver(rx, rx_serial);
    engine.poll()
}

fn report(
    engine: &mut Engine,
    rx: &str,
    rx_serial: Option<&str>,
    observations: Vec<TxObservation>,
) -> Vec<EngineEvent> {
    engine
        .adapter_mut()
        .set_observations(rx, rx_serial, observations);
    engine.poll()
}

fn set_skydive(engine: &mut Engine, tx: &TxId) {
    let events = engine.set_tx_mode(tx, TxMode::Skydive);
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::ModeChanged { tx_id, mode } if tx_id == tx && *mode == TxMode::Skydive
    )));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FiredAction {
    action: AiAction,
    source: GestureSource,
    tx_id: TxId,
    outcome: ActionOutcome,
}

fn fired_actions(events: &[EngineEvent]) -> Vec<FiredAction> {
    events
        .iter()
        .filter_map(|event| match event {
            EngineEvent::Action {
                action,
                source,
                tx_id,
                outcome,
                ..
            } => Some(FiredAction {
                action: *action,
                source: *source,
                tx_id: tx_id.clone(),
                outcome: outcome.clone(),
            }),
            _ => None,
        })
        .collect()
}

fn guard_confirmed(guard: &GuardEvent) -> bool {
    matches!(guard, GuardEvent::StopConfirmed { .. })
}

fn guard_events(events: &[EngineEvent]) -> Vec<&GuardEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            EngineEvent::Guard(guard) => Some(guard),
            _ => None,
        })
        .collect()
}

fn gate_denials(events: &[EngineEvent]) -> Vec<GateDenial> {
    events
        .iter()
        .filter_map(|event| match event {
            EngineEvent::GateDenied { denial, .. } => Some(*denial),
            _ => None,
        })
        .collect()
}

/// Connect rx-1 with a single verified Skydive transmitter in TX1.
fn std_setup(engine: &mut Engine, tx_serial: &str) -> TxId {
    verify_short_and_double(engine);
    connect_rx(engine, "rx-1", Some("RX000000000001"));
    report(
        engine,
        "rx-1",
        Some("RX000000000001"),
        vec![observation(
            "rx-1",
            Some("RX000000000001"),
            TxSlot::Tx1,
            Some(tx_serial),
        )],
    );
    let tx = serial_id(tx_serial);
    set_skydive(engine, &tx);
    tx
}

#[test]
fn defaults_are_fail_closed() {
    let engine = BridgeEngine::with_defaults(MockReceiverAdapter::new(), FakeTarget::new());
    let config = engine.config();
    assert!(!config.master_enabled);
    assert!(!config.auto_start);
    assert_eq!(config.double_tap_window_ms, 350);
    assert_eq!(
        config.skydive_launch_shortcut.as_deref(),
        Some("Ctrl+Shift+Space")
    );
    assert_eq!(
        engine.capabilities().get(Capability::LowerShortPress),
        SupportState::Unverified
    );
    assert!(!engine.recognizer().double_press_supported());

    let mut engine = engine;
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    // Master off and Transmitter Default Normal: denied twice over.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 100));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(gate_denials(&events), vec![GateDenial::MasterDisabled]);
    assert!(engine.target().calls.is_empty());

    // Master on, still Normal mode.
    engine.set_master_enabled(true);
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 200));
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);
    assert!(engine.target().calls.is_empty());

    // Skydive mode, capability still unverified.
    set_skydive(&mut engine, &serial_id("TXA00000000001"));
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 300));
    assert_eq!(
        gate_denials(&events),
        vec![GateDenial::CapabilityNotVerified(
            Capability::LowerShortPress
        )]
    );
    assert!(engine.target().calls.is_empty());
}

#[test]
fn tx_a_alone_in_skydive_fires_toggle_and_second_press_stops() {
    let mut engine = default_engine();
    let tx_a = std_setup(&mut engine, "TXA00000000001");
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx1),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == tx_a
    ));

    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert_eq!(
        fired_actions(&events),
        vec![FiredAction {
            action: AiAction::ToggleSkydiveListening,
            source: GestureSource::SinglePress,
            tx_id: tx_a.clone(),
            outcome: ActionOutcome::ListeningStarted,
        }]
    );
    assert_eq!(engine.target().state, SkydiveState::Listening);
    assert_eq!(engine.target().calls, vec!["start"]);
    assert_eq!(engine.guard().owned_by(), Some(&tx_a));

    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 2_000));
    assert_eq!(
        fired_actions(&events),
        vec![FiredAction {
            action: AiAction::ToggleSkydiveListening,
            source: GestureSource::SinglePress,
            tx_id: tx_a,
            outcome: ActionOutcome::ListeningStopped,
        }]
    );
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
    assert_eq!(engine.guard().owned_by(), None);
}

#[test]
fn a_start_confirmed_late_is_owned_like_a_start_confirmed_at_once() {
    use smb_core::status::FeedbackKind;
    use smb_dji::engine::LATE_START_CONFIRM_MS;

    let mut target = FakeTarget::new();
    target.start_confirmed = false;
    let mut engine = engine_with(target);
    let tx_a = std_setup(&mut engine, "TXA00000000001");
    engine.tick(1_000);

    // The press issues the start; the target cannot confirm it in time.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert!(matches!(
        fired_actions(&events).as_slice(),
        [FiredAction {
            outcome: ActionOutcome::Unconfirmed(_),
            ..
        }]
    ));
    assert_eq!(
        events
            .iter()
            .find_map(EngineEvent::feedback)
            .map(|f| f.kind),
        Some(FeedbackKind::Warning)
    );
    assert_eq!(engine.guard().owned_by(), None);
    assert!(engine.start_awaiting_confirmation());

    // Still connecting: nothing is assumed.
    engine.tick(3_000);
    assert_eq!(
        engine.note_listening_observed(ListeningState::Unknown),
        None
    );
    assert_eq!(engine.note_listening_observed(ListeningState::Off), None);
    assert_eq!(engine.guard().owned_by(), None);
    assert!(engine.start_awaiting_confirmation());

    // Four seconds after the press Skydive is listening: it is this start.
    engine.tick(5_000);
    let event = engine
        .note_listening_observed(ListeningState::On)
        .expect("late confirmation");
    match &event {
        EngineEvent::ListeningStartConfirmedLate { tx_id, feedback } => {
            assert_eq!(tx_id, &tx_a);
            assert_eq!(feedback.kind, FeedbackKind::Done);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    // The newer feedback replaces the warning of the press.
    assert_eq!(event.feedback().map(|f| f.kind), Some(FeedbackKind::Done));
    assert!(!event.is_warning());
    assert_eq!(engine.guard().owned_by(), Some(&tx_a));
    assert!(!engine.start_awaiting_confirmation());
    // The time limit counts from the press (1 s), not from the observation.
    assert_eq!(engine.listening_time_remaining_ms(), Some(600_000 - 4_000));
    // Reported once only.
    assert_eq!(engine.note_listening_observed(ListeningState::On), None);

    // The next press stops the session the guard owns.
    engine.target_mut().state = SkydiveState::Listening;
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 9_000));
    assert!(matches!(
        fired_actions(&events).as_slice(),
        [FiredAction {
            outcome: ActionOutcome::ListeningStopped,
            ..
        }]
    ));
    assert_eq!(engine.guard().owned_by(), None);

    // Listening that turns on long after an unconfirmed start is not ours.
    engine.target_mut().state = SkydiveState::IdleNotListening;
    engine.tick(20_000);
    let _ = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 20_000));
    assert!(engine.start_awaiting_confirmation());
    engine.tick(20_000 + LATE_START_CONFIRM_MS + 1);
    assert!(!engine.start_awaiting_confirmation());
    assert_eq!(engine.note_listening_observed(ListeningState::On), None);
    assert_eq!(engine.guard().owned_by(), None);

    // A new press supersedes a start that is still waiting, and a sleep
    // forgets it.
    engine.tick(60_000);
    let _ = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 60_000));
    assert!(engine.start_awaiting_confirmation());
    let _ = engine.on_sleep_resume();
    assert!(!engine.start_awaiting_confirmation());
    assert_eq!(engine.note_listening_observed(ListeningState::On), None);
    assert_eq!(engine.guard().owned_by(), None);
}

#[test]
fn tx_b_alone_in_normal_mode_never_fires() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXB00000000002"),
        )],
    );
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx1),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == serial_id("TXB00000000002")
    ));

    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);
    assert!(engine.target().calls.is_empty());
    assert!(engine.guard().owned_by().is_none());
}

#[test]
fn tx_a_and_tx_b_simultaneous_use_verified_per_tx_attribution() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![
            observation("rx-1", Some("RX1"), TxSlot::Tx1, Some("TXA00000000001")),
            observation("rx-1", Some("RX1"), TxSlot::Tx2, Some("TXB00000000002")),
        ],
    );
    let tx_a = serial_id("TXA00000000001");
    let tx_b = serial_id("TXB00000000002");
    set_skydive(&mut engine, &tx_a);
    // TX B stays in Normal.

    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx1),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == tx_a
    ));
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx2),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == tx_b
    ));

    // TX B in Normal mode never fires.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx2, 1_000));
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);
    assert!(fired_actions(&events).is_empty());
    assert!(engine.target().calls.is_empty());

    // TX A in Skydive fires, and only for TX A.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 2_000));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].tx_id, tx_a);
    assert_eq!(actions[0].outcome, ActionOutcome::ListeningStarted);
}

#[test]
fn duplicate_serial_is_ambiguous_and_never_fires() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    // The same transmitter serial appears in two slots: the resolver cannot
    // tell which transmitter a button belongs to and must fail closed.
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![
            observation("rx-1", Some("RX1"), TxSlot::Tx1, Some("TXA00000000001")),
            observation("rx-1", Some("RX1"), TxSlot::Tx2, Some("TXA00000000001")),
        ],
    );
    // Even if Skydive mode were pre-configured for that serial, attribution is
    // Ambiguous so no action can fire.
    set_skydive(&mut engine, &serial_id("TXA00000000001"));
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx1),
        Some(TxAttribution::Ambiguous { .. })
    ));
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx2),
        Some(TxAttribution::Ambiguous { .. })
    ));

    for slot in [TxSlot::Tx1, TxSlot::Tx2] {
        let events = engine.handle_button(lower_short("rx-1", slot, 1_000));
        assert!(fired_actions(&events).is_empty());
        assert_eq!(
            gate_denials(&events),
            vec![GateDenial::AttributionNotVerified]
        );
    }
    assert!(engine.target().calls.is_empty());

    // Two receivers reporting the same serial are ambiguous as well.
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    connect_rx(&mut engine, "rx-mobile", Some("RX2"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    report(
        &mut engine,
        "rx-mobile",
        Some("RX2"),
        vec![observation(
            "rx-mobile",
            Some("RX2"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    set_skydive(&mut engine, &serial_id("TXA00000000001"));
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx1),
        Some(TxAttribution::Ambiguous { .. })
    ));
    assert!(matches!(
        engine.attribution_for("rx-mobile", TxSlot::Tx1),
        Some(TxAttribution::Ambiguous { .. })
    ));
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    assert!(engine.target().calls.is_empty());
}

#[test]
fn mode_profiles_follow_tx_identity_across_slot_swap() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![
            observation("rx-1", Some("RX1"), TxSlot::Tx1, Some("TXA00000000001")),
            observation("rx-1", Some("RX1"), TxSlot::Tx2, Some("TXB00000000002")),
        ],
    );
    let tx_a = serial_id("TXA00000000001");
    set_skydive(&mut engine, &tx_a);

    // Swap the transmitters between slots: TX A is now in TX2, TX B in TX1.
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![
            observation("rx-1", Some("RX1"), TxSlot::Tx1, Some("TXB00000000002")),
            observation("rx-1", Some("RX1"), TxSlot::Tx2, Some("TXA00000000001")),
        ],
    );
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx2),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == tx_a
    ));

    // TX1 is now TX B (Normal): denied.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);
    assert!(engine.target().calls.is_empty());

    // TX2 is now TX A (Skydive): fires for TX A.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx2, 2_000));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].tx_id, tx_a);
    assert_eq!(actions[0].outcome, ActionOutcome::ListeningStarted);

    // Switching TX A back to Normal stops the app-owned session.
    let events = engine.set_tx_mode(&tx_a, TxMode::Normal);
    assert!(guard_events(&events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.guard().owned_by(), None);
}

#[test]
fn reversed_connection_order_and_reconnect_keep_serial_identity() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    // TX B (Normal) is observed first, TX A (Skydive) second.
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx2,
            Some("TXB00000000002"),
        )],
    );
    let tx_a = serial_id("TXA00000000001");
    set_skydive(&mut engine, &tx_a);
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![
            observation("rx-1", Some("RX1"), TxSlot::Tx2, Some("TXB00000000002")),
            observation("rx-1", Some("RX1"), TxSlot::Tx1, Some("TXA00000000001")),
        ],
    );

    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert_eq!(fired_actions(&events).len(), 1);
    assert_eq!(fired_actions(&events)[0].tx_id, tx_a);
    assert_eq!(engine.target().calls, vec!["start"]);

    // Unplug and reconnect with a different connection order and slots
    // swapped: TX A still resolves to the Skydive profile by serial.
    engine.adapter_mut().disconnect_receiver("rx-1");
    let unplug_events = engine.poll();
    assert!(guard_events(&unplug_events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert_eq!(engine.target().calls, vec!["start", "stop"]);

    connect_rx(&mut engine, "rx-2", Some("RX2"));
    report(
        &mut engine,
        "rx-2",
        Some("RX2"),
        vec![
            observation("rx-2", Some("RX2"), TxSlot::Tx1, Some("TXB00000000002")),
            observation("rx-2", Some("RX2"), TxSlot::Tx2, Some("TXA00000000001")),
        ],
    );
    let events = engine.handle_button(lower_short("rx-2", TxSlot::Tx2, 5_000));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].tx_id, tx_a);
    assert_eq!(actions[0].outcome, ActionOutcome::ListeningStarted);
}

#[test]
fn standard_and_mobile_receiver_inherit_serial_identity_but_lock_when_serial_missing() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-standard", Some("RXSTANDARD0001"));
    report(
        &mut engine,
        "rx-standard",
        Some("RXSTANDARD0001"),
        vec![observation(
            "rx-standard",
            Some("RXSTANDARD0001"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let tx_a = serial_id("TXA00000000001");
    set_skydive(&mut engine, &tx_a);

    // Same transmitter moves to the mobile receiver, same serial: the
    // identity and Skydive profile are inherited.
    engine.adapter_mut().disconnect_receiver("rx-standard");
    engine.poll();
    connect_rx(&mut engine, "rx-mobile", Some("RXMOBILE000001"));
    report(
        &mut engine,
        "rx-mobile",
        Some("RXMOBILE000001"),
        vec![observation(
            "rx-mobile",
            Some("RXMOBILE000001"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    assert!(matches!(
        engine.attribution_for("rx-mobile", TxSlot::Tx1),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == tx_a
    ));
    let events = engine.handle_button(lower_short("rx-mobile", TxSlot::Tx1, 3_000));
    assert_eq!(fired_actions(&events).len(), 1);
    assert_eq!(fired_actions(&events)[0].tx_id, tx_a);

    // If the mobile receiver cannot report a serial, attribution locks instead
    // of guessing from slot number or connection order.
    report(
        &mut engine,
        "rx-mobile",
        Some("RXMOBILE000001"),
        vec![observation(
            "rx-mobile",
            Some("RXMOBILE000001"),
            TxSlot::Tx1,
            None,
        )],
    );
    assert!(matches!(
        engine.attribution_for("rx-mobile", TxSlot::Tx1),
        Some(TxAttribution::Ambiguous { .. })
    ));
    let events = engine.handle_button(lower_short("rx-mobile", TxSlot::Tx1, 4_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(
        gate_denials(&events),
        vec![GateDenial::AttributionNotVerified]
    );
}

#[test]
fn manual_registration_is_explicit_and_stales_on_topology_change() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation("rx-1", Some("RX1"), TxSlot::Tx1, None)],
    );
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx1),
        Some(TxAttribution::Ambiguous { .. })
    ));

    // Without a manual binding nothing fires.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());

    // Explicit manual registration verifies the slot.
    let target_obs = observation("rx-1", Some("RX1"), TxSlot::Tx1, None);
    let manual_id = engine
        .register_manual_binding(&target_obs, "My Skydive TX")
        .expect("manual binding");
    assert_eq!(manual_id, TxId::manual_binding("My Skydive TX").unwrap());
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx1),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == manual_id
    ));
    set_skydive(&mut engine, &manual_id);
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 2_000));
    assert_eq!(fired_actions(&events).len(), 1);
    assert_eq!(fired_actions(&events)[0].tx_id, manual_id);

    // Moving the transmitter to another slot changes the topology: the
    // manual binding is stale and must not be guessed onto the new slot.
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation("rx-1", Some("RX1"), TxSlot::Tx2, None)],
    );
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx2),
        Some(TxAttribution::Ambiguous { .. })
    ));
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 3_000));
    assert!(fired_actions(&events).is_empty());

    // Re-confirmation is explicit: register again for the new topology.
    let moved_obs = observation("rx-1", Some("RX1"), TxSlot::Tx2, None);
    let manual_id_moved = engine
        .register_manual_binding(&moved_obs, "My Skydive TX")
        .expect("manual re-binding");
    assert_eq!(manual_id_moved, manual_id);
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx2, 4_000));
    assert_eq!(fired_actions(&events).len(), 1);

    // Revoking the binding restores fail-closed ambiguity.
    let (removed, revoke_events) = engine.revoke_manual_binding("rx-1", TxSlot::Tx2);
    assert!(removed);
    let _ = revoke_events;
    assert!(matches!(
        engine.attribution_for("rx-1", TxSlot::Tx2),
        Some(TxAttribution::Ambiguous { .. })
    ));
}

#[test]
fn upper_buttons_and_lower_long_press_never_fire_ai_actions() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    verify_double(&mut engine);
    let tx_a = std_setup(&mut engine, "TXA00000000001");
    assert_eq!(tx_a, serial_id("TXA00000000001"));

    let all_actions = [
        RawButtonAction::Press,
        RawButtonAction::Release,
        RawButtonAction::ShortPress,
        RawButtonAction::LongPress,
    ];
    let mut ts = 1_000;
    for button in [ButtonKind::UpperPowerRec, ButtonKind::Unknown] {
        for action in all_actions {
            let events =
                engine.handle_button(raw_button("rx-1", Some(TxSlot::Tx1), button, action, ts));
            assert!(
                fired_actions(&events).is_empty(),
                "{button:?}/{action:?} fired"
            );
            assert!(events
                .iter()
                .any(|event| matches!(event, EngineEvent::ButtonIgnored { .. })));
            ts += 1_000;
        }
    }
    assert!(engine.target().calls.is_empty());

    // A lower-link long press is native pairing: no AI action, and it cancels
    // a pending single press for that transmitter.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 10_000));
    assert!(fired_actions(&events).is_empty());
    let events = engine.handle_button(lower_long("rx-1", TxSlot::Tx1, 10_100));
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(20_000);
    assert!(fired_actions(&events).is_empty());
    assert!(engine.target().calls.is_empty());
    assert_eq!(engine.recognizer().pending_count(), 0);
}

#[test]
fn double_press_waits_for_window_and_stops_task_only() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    verify_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let tx_a = serial_id("TXA00000000001");
    set_skydive(&mut engine, &tx_a);
    assert!(engine.recognizer().double_press_supported());

    // First press never pre-fires: nothing happens before the window closes.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    assert!(engine.target().calls.is_empty());
    assert_eq!(engine.recognizer().pending_count(), 1);

    // Second press inside the window: StopSkydiveTask only. No Skydive task
    // is running yet, so the engine safely skips the task stop without any
    // toggle or target call.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_200));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, AiAction::StopSkydiveTask);
    assert_eq!(actions[0].source, GestureSource::DoublePress);
    assert!(matches!(actions[0].outcome, ActionOutcome::Skipped(_)));
    assert!(engine.target().calls.is_empty());
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);

    // A trailing press inside the suppression window is swallowed.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_300));
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(1_600);
    assert!(fired_actions(&events).is_empty());

    // A lone press after the suppression window expires fires toggle once.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 2_000));
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(2_349);
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(2_350);
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, AiAction::ToggleSkydiveListening);
    assert_eq!(actions[0].source, GestureSource::SinglePress);
    assert_eq!(actions[0].outcome, ActionOutcome::ListeningStarted);

    // Double press while a Skydive task (not listening) is running stops the
    // task; the listening state is Unknown so no toggle happens.
    engine.target_mut().state = SkydiveState::TaskRunning;
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 3_000));
    assert!(fired_actions(&events).is_empty());
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 3_100));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, AiAction::StopSkydiveTask);
    assert_eq!(actions[0].outcome, ActionOutcome::TaskStopped);
    assert_eq!(engine.target().calls, vec!["start", "stop_task"]);
}

#[test]
fn unsupported_double_press_uses_short_press_only() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    // LowerDoublePress is left Unverified: double press is unsupported.
    let tx_a = std_setup(&mut engine, "TXA00000000001");
    assert!(!engine.recognizer().double_press_supported());

    // Each press behaves as a short press immediately; no double-press gesture
    // and no task stop is produced.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_000));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, AiAction::ToggleSkydiveListening);
    assert_eq!(actions[0].source, GestureSource::SinglePress);
    assert_eq!(actions[0].tx_id, tx_a);
    assert_eq!(engine.recognizer().pending_count(), 0);

    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_100));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, AiAction::ToggleSkydiveListening);
    assert_eq!(actions[0].outcome, ActionOutcome::ListeningStopped);
    assert!(!engine.target().calls.contains(&"stop_task"));
}

#[test]
fn second_press_exactly_at_window_deadline_counts_as_double() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    verify_double(&mut engine);
    engine.target_mut().state = SkydiveState::TaskRunning;
    std_setup(&mut engine, "TXA00000000001");

    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_350));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, AiAction::StopSkydiveTask);
    assert_eq!(actions[0].outcome, ActionOutcome::TaskStopped);
}

#[test]
fn receiver_unplug_cancels_pending_double_tap_and_never_acts_while_disconnected() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    verify_double(&mut engine);
    let tx_a = std_setup(&mut engine, "TXA00000000001");

    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(engine.recognizer().pending_count(), 1);

    // RX unplug during the double-tap window cancels the pending gesture
    // immediately; the second press after reconnect is a new single press.
    engine.adapter_mut().disconnect_receiver("rx-1");
    let events = engine.poll();
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::GestureCancelled {
            reason: CancelReason::RxUnplugged,
            count: 1
        }
    )));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(engine.recognizer().pending_count(), 0);
    assert!(engine.attribution_for("rx-1", TxSlot::Tx1).is_none());

    // Ticks after the disconnect never fire a stale gesture.
    let events = engine.tick(2_000);
    assert!(fired_actions(&events).is_empty());
    assert!(engine.target().calls.is_empty());

    // Button events for the unplugged receiver are denied.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_500));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(
        gate_denials(&events),
        vec![GateDenial::AttributionNotVerified]
    );

    // Reconnect and press again inside the old window: treated as a fresh
    // single press, never as the second half of the old double tap.
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_600));
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(1_700);
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(1_950);
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].action, AiAction::ToggleSkydiveListening);
    assert_eq!(actions[0].source, GestureSource::SinglePress);
    assert_eq!(actions[0].tx_id, tx_a);
    assert!(!engine.target().calls.contains(&"stop_task"));
}

#[test]
fn tx_disconnect_cancels_pending_and_stops_app_owned_session() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    verify_double(&mut engine);
    let tx_a = std_setup(&mut engine, "TXA00000000001");

    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(1_400);
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );
    assert_eq!(engine.guard().owned_by(), Some(&tx_a));

    // Arm a pending double tap, then remove the transmitter from the topology.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 2_000));
    assert!(fired_actions(&events).is_empty());
    let events = report(&mut engine, "rx-1", Some("RX1"), vec![]);
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::GestureCancelled {
            reason: CancelReason::TxDisconnected,
            count: 1
        }
    )));
    assert!(guard_events(&events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
    assert_eq!(engine.guard().owned_by(), None);

    // Nothing happens after the transmitter is gone.
    let events = engine.tick(3_000);
    assert!(fired_actions(&events).is_empty());
}

#[test]
fn sleep_resume_cancels_gestures_stops_owned_session_and_clears_topology() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    verify_double(&mut engine);
    let tx_a = std_setup(&mut engine, "TXA00000000001");

    // Start listening and then arm a pending double tap.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(1_400);
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 2_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(engine.recognizer().pending_count(), 1);

    let events = engine.on_sleep_resume();
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::GestureCancelled {
            reason: CancelReason::SleepResume,
            count: 1
        }
    )));
    assert!(guard_events(&events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
    assert_eq!(engine.guard().owned_by(), None);
    assert_eq!(engine.recognizer().pending_count(), 0);
    assert!(engine.observations().is_empty());

    // After resume the topology must be re-reported before any button can act.
    let events = engine.tick(5_000);
    assert!(fired_actions(&events).is_empty());
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 6_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(
        gate_denials(&events),
        vec![GateDenial::AttributionNotVerified]
    );

    // Once the adapter re-reports the topology, TX A works again.
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 7_000));
    assert!(fired_actions(&events).is_empty());
    let events = engine.tick(7_400);
    assert_eq!(fired_actions(&events)[0].tx_id, tx_a);
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );
}

#[test]
fn sleep_resume_does_not_operate_when_state_is_unknown() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    engine.target_mut().state = SkydiveState::Unknown;
    // No session owned: guard must be a no-op.
    let events = engine.on_sleep_resume();
    assert!(guard_events(&events)
        .iter()
        .any(|guard| !guard.is_warning()));
    assert!(engine.target().calls.is_empty());

    // Owned session with TaskRunning (unknown listening state): no stop call.
    let mut engine = engine_with(FakeTarget::with_state(SkydiveState::Listening));
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let tx_a = serial_id("TXA00000000001");
    set_skydive(&mut engine, &tx_a);
    // Because the target is already listening, a toggle stops it (and guard
    // did not own anything). Prepare an owned session explicitly instead.
    let mut engine = engine_with(FakeTarget::new());
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    set_skydive(&mut engine, &tx_a);
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );
    assert!(engine.guard().owned_by().is_some());
    engine.target_mut().state = SkydiveState::TaskRunning;
    let events = engine.on_sleep_resume();
    assert!(guard_events(&events)
        .iter()
        .all(|guard| !guard_confirmed(guard)));
    assert_eq!(engine.target().calls, vec!["start"]);
}

#[test]
fn other_usb_devices_and_unknown_protocol_frames_do_not_react() {
    let mut engine = default_engine();
    let tx_a = std_setup(&mut engine, "TXA00000000001");

    engine
        .adapter_mut()
        .push_unrelated_usb_device("USB keyboard (VID 1234 PID 5678)");
    engine
        .adapter_mut()
        .push_unrelated_usb_device("USB audio headset");
    engine
        .adapter_mut()
        .feed_duml_hex("rx-1", UNKNOWN_PROTOCOL_FRAME, 100)
        .expect("feed unknown frame");
    let events = engine.poll();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, EngineEvent::UnrelatedUsbIgnored { .. }))
            .count(),
        2
    );
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::ProtocolUnknown { .. })));
    assert!(fired_actions(&events).is_empty());
    assert!(engine.target().calls.is_empty());
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.guard().owned_by(), None);

    // The bridge state is untouched: TX A still works.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert_eq!(fired_actions(&events)[0].tx_id, tx_a);
}

#[test]
fn skydive_manual_open_close_sync_and_unknown_state_noop() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let tx_a = serial_id("TXA00000000001");
    set_skydive(&mut engine, &tx_a);

    // User opens Skydive manually (not app-owned). The guard does not own it
    // and must not interfere.
    engine.target_mut().state = SkydiveState::Listening;
    assert!(engine.sync_listening_state().is_none());
    assert_eq!(engine.guard().owned_by(), None);
    assert!(engine.target().calls.is_empty());

    // A toggle gesture closes the manually opened session and confirms.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].outcome, ActionOutcome::ListeningStopped);
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.target().calls, vec!["stop"]);

    // App starts a session, then the user closes it manually: guard sync
    // detects the manual close and forgets ownership without calling target.
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 2_000));
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );
    assert_eq!(engine.guard().owned_by(), Some(&tx_a));
    engine.target_mut().state = SkydiveState::IdleNotListening;
    let sync_event = engine
        .sync_listening_state()
        .expect("manual close detected");
    assert!(matches!(sync_event, EngineEvent::Guard(_)));
    assert_eq!(engine.guard().owned_by(), None);
    assert_eq!(engine.target().calls, vec!["stop", "start"]);

    // With smart single press OFF, TaskRunning keeps the legacy no-op and
    // Unknown is never toggled or operated. (Smart ON with TaskRunning is
    // covered by the dedicated smart-single-press tests.)
    engine.set_smart_single_press(false);
    for state in [SkydiveState::TaskRunning, SkydiveState::Unknown] {
        engine.target_mut().state = state;
        let calls_before = engine.target().calls.len();
        let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 3_000));
        let actions = fired_actions(&events);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0].outcome, ActionOutcome::Skipped(_)));
        assert_eq!(engine.target().calls.len(), calls_before);
        assert_eq!(engine.target().state, state);

        let exit_events = engine.on_app_exit();
        assert!(guard_events(&exit_events)
            .iter()
            .all(|guard| !guard_confirmed(guard)));
        assert_eq!(engine.target().calls.len(), calls_before);
    }
}

#[test]
fn listen_guard_attempts_stop_on_disconnect_and_warns_if_unconfirmed() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    std_setup(&mut engine, "TXA00000000001");

    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );
    assert!(engine.guard().owned_by().is_some());

    // The target does not confirm the stop: the guard must surface a warning
    // and keep ownership so it can retry on the next trigger.
    engine.target_mut().stop_confirmed = false;
    engine.adapter_mut().disconnect_receiver("rx-1");
    let events = engine.poll();
    let guards = guard_events(&events);
    assert!(!guards.is_empty());
    assert!(guards.iter().all(|guard| guard.is_warning()));
    assert!(events.iter().any(EngineEvent::is_warning));
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
    assert_eq!(engine.target().state, SkydiveState::Listening);
    assert!(engine.guard().owned_by().is_some());

    // A later app-exit retries the stop and now succeeds.
    engine.target_mut().stop_confirmed = true;
    let events = engine.on_app_exit();
    assert!(guard_events(&events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.guard().owned_by(), None);
    assert_eq!(engine.target().calls, vec!["start", "stop", "stop"]);
}

#[test]
fn disabling_master_switch_stops_owned_session_and_cancels_pending() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    verify_double(&mut engine);
    std_setup(&mut engine, "TXA00000000001");

    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    // Note: with double supported a Press is pending. Start listening first by
    // letting the window expire.
    let events = engine.tick(1_400);
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );
    assert!(engine.guard().owned_by().is_some());
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 2_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(engine.recognizer().pending_count(), 1);

    let events = engine.set_master_enabled(false);
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::GestureCancelled {
            reason: CancelReason::MasterDisabled,
            count: 1
        }
    )));
    assert!(guard_events(&events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.guard().owned_by(), None);
    assert_eq!(engine.target().calls, vec!["start", "stop"]);

    // With the master off, nothing reaches the recognizer or the target.
    let events = engine.handle_button(lower_press("rx-1", TxSlot::Tx1, 3_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(gate_denials(&events), vec![GateDenial::MasterDisabled]);
    let events = engine.tick(4_000);
    assert!(fired_actions(&events).is_empty());
}

#[test]
fn only_allowlisted_get_version_frame_can_be_sent() {
    // The dangerous commands of the specification are forbidden.
    assert!(is_forbidden_command_id(0x00, 0x33)); // clock sync
    assert!(is_forbidden_command_id(0x00, 0x07)); // TX storage format
    assert!(is_forbidden_command_id(0x5B, 0x01)); // generic setting write
                                                  // Unknown command ids fail closed.
    assert!(is_forbidden_command_id(0x12, 0x34));
    assert!(is_forbidden_command_id(0x00, 0x02));
    // Only the single frame-transmitting Get version command is not
    // forbidden; passive device pushes are allowlisted for decoding but can
    // never be transmitted by the host.
    assert!(!is_forbidden_command_id(0x00, 0x01)); // Get version (active)
    assert!(is_forbidden_command_id(0x5B, 0x03)); // passive push is not transmittable
    assert_eq!(AllowedReadOnlyCommand::from_command_id(0x5B, 0x03), None);
    assert_eq!(AllowedReadOnlyCommand::from_command_id(0x00, 0x33), None);
    assert!(!AllowedReadOnlyCommand::DumlV2GetVersion.is_passive());
    assert!(AllowedReadOnlyCommand::PassiveListenOnly.is_passive());

    // A frame can only be constructed for a matching, transmittable
    // allowlisted command. Write commands and passive commands are rejected.
    assert!(AllowlistedCommandFrame::new(
        AllowedReadOnlyCommand::DumlV2GetVersion,
        0x00,
        0x33,
        vec![0x55],
    )
    .is_none());
    assert!(AllowlistedCommandFrame::new(
        AllowedReadOnlyCommand::PassiveListenOnly,
        0x5B,
        0x03,
        vec![0x55],
    )
    .is_none());

    let frame = build_get_version_v2(0x0100);
    assert_eq!(frame.command(), AllowedReadOnlyCommand::DumlV2GetVersion);
    assert_eq!(frame.cmd_set(), 0x00);
    assert_eq!(frame.cmd_id(), 0x01);
    assert_eq!(
        frame.bytes(),
        &[0x55, 0x0D, 0x04, 0x33, 0x02, 0x5A, 0x00, 0x01, 0x40, 0x00, 0x01, 0x72, 0x91]
    );

    // Through the engine only Get version is ever transmitted.
    let mut engine = default_engine();
    let _tx_a = std_setup(&mut engine, "TXA00000000001");
    let _ = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    let events = engine.request_receiver_version("rx-1", 0x0100);
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::VersionRequestSent { seq, .. } if *seq == 0x0100
    )));
    assert_eq!(engine.adapter().transmitted_count(), 1);
    let sent = &engine.adapter().transmitted()[0];
    assert_eq!(sent.command(), AllowedReadOnlyCommand::DumlV2GetVersion);
    assert_eq!(sent.bytes(), frame.bytes());
    assert_eq!(
        build_get_version_v2(0x0100).into_bytes(),
        frame.into_bytes()
    );

    // Requests for an unconnected receiver are not transmitted.
    let events = engine.request_receiver_version("rx-unknown", 7);
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::AdapterError { .. })));
    assert_eq!(engine.adapter().transmitted_count(), 1);

    // A transport failure is reported, not retried with another command.
    engine.adapter_mut().fail_next_transmit("cable unplugged");
    let events = engine.request_receiver_version("rx-1", 8);
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::AdapterError { .. })));
    assert_eq!(engine.adapter().transmitted_count(), 1);
}

#[test]
fn passive_duml_stream_yields_routing_and_receiver_model_without_enabling_buttons() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    engine
        .adapter_mut()
        .feed_duml_hex("rx-duml", IDENTITY_2TX, 10)
        .expect("feed identity");
    engine
        .adapter_mut()
        .feed_duml_hex("rx-duml", VERRESP_DM203, 11)
        .expect("feed version response");
    engine
        .adapter_mut()
        .feed_duml_hex("rx-duml", STATUS_2TX, 12)
        .expect("feed status");

    let events = engine.poll();
    let audio = events.iter().find_map(|event| match event {
        EngineEvent::AudioRouting { status, .. } => Some(*status),
        _ => None,
    });
    assert_eq!(
        audio.or_else(|| engine.audio_routing("rx-duml")),
        Some(AudioRoutingStatus::StereoIndependent)
    );
    let info = engine
        .receiver_info("rx-duml")
        .expect("receiver info from version response");
    assert_eq!(info.model, ReceiverModel::MicMini2S);
    assert_eq!(info.hardware_name.as_deref(), Some("DM203_RX"));

    // Topology arrived from real DUML frames: both transmitters are verified
    // by their hardware serials.
    let tx1 = serial_id("TX100000000001");
    let tx2 = serial_id("TX200000000001");
    assert!(matches!(
        engine.attribution_for("rx-duml", TxSlot::Tx1),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == tx1
    ));
    assert!(matches!(
        engine.attribution_for("rx-duml", TxSlot::Tx2),
        Some(TxAttribution::Verified { tx_id, .. }) if *tx_id == tx2
    ));

    // Stereo telemetry does not put any transmitter into Skydive mode: button
    // actions stay denied while the mode is Normal.
    let events = engine.handle_button(lower_short("rx-duml", TxSlot::Tx1, 1_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);

    // Switching TX1 to Skydive allows only TX1 to act.
    set_skydive(&mut engine, &tx1);
    let events = engine.handle_button(lower_short("rx-duml", TxSlot::Tx1, 2_000));
    let actions = fired_actions(&events);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].tx_id, tx1);
    assert_eq!(actions[0].outcome, ActionOutcome::ListeningStarted);

    // TX2 is still Normal.
    let events = engine.handle_button(lower_short("rx-duml", TxSlot::Tx2, 3_000));
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);
    assert!(fired_actions(&events).is_empty());

    // Audio routing labels are independent of button mode.
    assert_eq!(AudioRoutingStatus::MonoMixed.label(), "mixed");
    assert_eq!(
        AudioRoutingStatus::StereoIndependent.label(),
        "independent channels available"
    );
    assert_eq!(
        AudioRoutingStatus::Unverified.label(),
        "separation unverified"
    );
    assert!(AudioRoutingStatus::StereoIndependent.claims_separation());
    assert!(!AudioRoutingStatus::Unverified.claims_separation());

    // A Mic 3 receiver is classified from DM303_RX.
    engine
        .adapter_mut()
        .feed_duml_hex("rx-duml-3", VERRESP_DM303, 20)
        .expect("feed mic 3 version response");
    engine.poll();
    let info3 = engine.receiver_info("rx-duml-3").expect("Mic 3 info");
    assert_eq!(info3.model, ReceiverModel::Mic3);
    assert_eq!(info3.hardware_name.as_deref(), Some("DM303_RX"));
}

#[test]
fn transmitter_snapshot_replaces_stale_slots_and_reconnect_resets_state() {
    let mut engine = default_engine();
    let tx_a = std_setup(&mut engine, "TXA00000000001");
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    assert_eq!(
        fired_actions(&events)[0].outcome,
        ActionOutcome::ListeningStarted
    );

    // Reconnecting the same receiver instance without an explicit disconnect
    // resets its topology: the old verification is gone, the guard stops the
    // app-owned session, and no stale button press is accepted.
    connect_rx(&mut engine, "rx-1", Some("RX1"));
    assert!(engine.observations().is_empty());
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert_eq!(engine.guard().owned_by(), None);
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 2_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(
        gate_denials(&events),
        vec![GateDenial::AttributionNotVerified]
    );

    // A new snapshot with the same serial restores verified attribution.
    report(
        &mut engine,
        "rx-1",
        Some("RX1"),
        vec![observation(
            "rx-1",
            Some("RX1"),
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 3_000));
    assert_eq!(fired_actions(&events)[0].tx_id, tx_a);

    // Adapter transport errors surface as warning events.
    engine
        .adapter_mut()
        .push_event(AdapterEvent::UnrelatedUsbDevice {
            description: "USB hub".to_string(),
        });
    let events = engine.poll();
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::UnrelatedUsbIgnored { .. })));
}

/// 受信機単位の HID COL01 レポート（TX 固有 ID なし・スロット未確定）を作る。
fn rx_level_lower_short(rx: &str, timestamp_ms: u64) -> RawButtonEvent {
    RawButtonEvent {
        rx_instance_id: rx.to_string(),
        tx_slot: None,
        button: ButtonKind::LowerLink,
        action: RawButtonAction::ShortPress,
        timestamp_ms,
        evidence: EventEvidence::Hid,
    }
}

#[test]
fn rx_level_hid_event_fails_closed_without_observation_or_rx_binding() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", None);
    assert!(matches!(
        engine.probe_rx_attribution("rx-1"),
        TxAttribution::Ambiguous { .. }
    ));
    let events = engine.handle_button(rx_level_lower_short("rx-1", 1_000));
    assert!(fired_actions(&events).is_empty());
    assert!(gate_denials(&events).contains(&GateDenial::AttributionNotVerified));
}

#[test]
fn rx_level_hid_event_fires_only_with_single_verified_tx() {
    let mut engine = default_engine();
    let tx = std_setup(&mut engine, "TXA00000000001");
    assert!(matches!(
        engine.probe_rx_attribution("rx-1"),
        TxAttribution::Verified { .. }
    ));
    let events = engine.handle_button(rx_level_lower_short("rx-1", 1_000));
    let fired = fired_actions(&events);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].tx_id, tx);
}

#[test]
fn rx_level_hid_event_with_two_tx_is_ambiguous_and_never_fires() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX000000000001"));
    report(
        &mut engine,
        "rx-1",
        Some("RX000000000001"),
        vec![
            observation(
                "rx-1",
                Some("RX000000000001"),
                TxSlot::Tx1,
                Some("TXA00000000001"),
            ),
            observation(
                "rx-1",
                Some("RX000000000001"),
                TxSlot::Tx2,
                Some("TXB00000000002"),
            ),
        ],
    );
    assert!(matches!(
        engine.probe_rx_attribution("rx-1"),
        TxAttribution::Ambiguous { .. }
    ));
    let events = engine.handle_button(rx_level_lower_short("rx-1", 1_000));
    assert!(fired_actions(&events).is_empty());
    assert!(gate_denials(&events).contains(&GateDenial::AttributionNotVerified));
}

#[test]
fn rx_level_hid_event_with_unverified_short_serial_is_ambiguous() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", Some("RX000000000001"));
    report(
        &mut engine,
        "rx-1",
        Some("RX000000000001"),
        vec![observation(
            "rx-1",
            Some("RX000000000001"),
            TxSlot::Tx1,
            Some("SHORT"),
        )],
    );
    assert!(matches!(
        engine.probe_rx_attribution("rx-1"),
        TxAttribution::Ambiguous { .. }
    ));
    let events = engine.handle_button(rx_level_lower_short("rx-1", 1_000));
    assert!(fired_actions(&events).is_empty());
    assert!(gate_denials(&events).contains(&GateDenial::AttributionNotVerified));
}

#[test]
fn rx_manual_binding_allows_rx_level_hid_short_press_and_revokes_fail_closed() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, "rx-1", None);
    let tx = engine
        .register_rx_manual_binding("rx-1", "HID単体RX")
        .expect("single rx with no observation must accept a receiver-level manual binding");
    assert!(
        matches!(&tx, TxId::ManualBinding(label) if label.contains("rx-1") && label.contains("HID単体RX"))
    );
    assert_eq!(engine.rx_manual_binding("rx-1"), Some(tx.clone()));
    assert!(matches!(
        engine.probe_rx_attribution("rx-1"),
        TxAttribution::Verified { tx_id, .. } if tx_id == tx
    ));
    set_skydive(&mut engine, &tx);

    let events = engine.handle_button(rx_level_lower_short("rx-1", 1_000));
    let fired = fired_actions(&events);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].tx_id, tx);

    // 2 台目の RX が接続された時点で手動登録は解除され、推測発火しない。
    let events = connect_rx(&mut engine, "rx-2", None);
    assert!(engine.rx_manual_binding("rx-1").is_none());
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::ManualBindingsRevoked { count: 1 })));
    assert!(matches!(
        engine.probe_rx_attribution("rx-1"),
        TxAttribution::Ambiguous { .. }
    ));
    assert!(engine.register_rx_manual_binding("rx-1", "x").is_err());
    assert!(engine.register_rx_manual_binding("rx-2", "x").is_err());
    let events = engine.handle_button(rx_level_lower_short("rx-1", 2_000));
    assert!(fired_actions(&events).is_empty());
}

#[test]
fn rx_manual_binding_revoked_on_reconnect_unplug_resume_and_observation() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);

    // 同じ RX の再接続で解除。
    connect_rx(&mut engine, "rx-1", None);
    engine
        .register_rx_manual_binding("rx-1", "HID単体RX")
        .unwrap();
    let events = connect_rx(&mut engine, "rx-1", None);
    assert!(engine.rx_manual_binding("rx-1").is_none());
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::ManualBindingsRevoked { count: 1 })));

    // USB 抜去で解除。
    engine
        .register_rx_manual_binding("rx-1", "HID単体RX")
        .unwrap();
    engine.adapter_mut().disconnect_receiver("rx-1");
    let events = engine.poll();
    assert!(engine.rx_manual_binding("rx-1").is_none());
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::ManualBindingsRevoked { count: 1 })));

    // スリープ復帰で解除。
    connect_rx(&mut engine, "rx-1", None);
    engine
        .register_rx_manual_binding("rx-1", "HID単体RX")
        .unwrap();
    let events = engine.on_sleep_resume();
    assert!(engine.rx_manual_binding("rx-1").is_none());
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::ManualBindingsRevoked { count: 1 })));

    // TX 観測が得られた RX では RX 単位の手動登録を拒否し、観測による帰属へ切り替える。
    connect_rx(&mut engine, "rx-1", None);
    report(
        &mut engine,
        "rx-1",
        None,
        vec![observation(
            "rx-1",
            None,
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    assert!(engine
        .register_rx_manual_binding("rx-1", "HID単体RX")
        .is_err());
    assert!(engine.rx_manual_binding("rx-1").is_none());
}

#[test]
fn double_press_capability_follows_real_device_confirmation() {
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    assert!(!engine.recognizer().double_press_supported());
    let events = engine.set_capability(Capability::LowerDoublePress, SupportState::Verified);
    assert!(events.is_empty());
    assert!(engine.recognizer().double_press_supported());
    let events = engine.set_capability(Capability::LowerDoublePress, SupportState::Unverified);
    assert!(events.is_empty());
    assert!(!engine.recognizer().double_press_supported());
}

#[test]
fn smart_single_press_on_stops_running_task_and_keeps_other_states() {
    // ON (default): TaskRunning → Stop Skydive; every other known state keeps
    // the existing toggle, and Unknown stays a guaranteed no-op.
    for (state, expected_call, expected_outcome) in [
        (
            SkydiveState::NotRunning,
            Some("start"),
            ActionOutcome::ListeningStarted,
        ),
        (
            SkydiveState::IdleNotListening,
            Some("start"),
            ActionOutcome::ListeningStarted,
        ),
        (
            SkydiveState::Listening,
            Some("stop"),
            ActionOutcome::ListeningStopped,
        ),
        (
            SkydiveState::TaskRunning,
            Some("stop_task"),
            ActionOutcome::TaskStopped,
        ),
    ] {
        let mut engine = engine_with(FakeTarget::with_state(state));
        assert!(engine.config().smart_single_press);
        let _tx = std_setup(&mut engine, "TXA00000000001");
        let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
        let fired = fired_actions(&events);
        assert_eq!(fired.len(), 1, "state {state:?} must act once");
        assert_eq!(fired[0].action, AiAction::ToggleSkydiveListening);
        assert_eq!(fired[0].outcome, expected_outcome, "state {state:?}");
        assert_eq!(
            engine.target().calls,
            expected_call.into_iter().collect::<Vec<_>>(),
            "state {state:?}"
        );
    }

    // Unknown: no operation even with smart single press ON.
    let mut engine = engine_with(FakeTarget::with_state(SkydiveState::Unknown));
    let _tx = std_setup(&mut engine, "TXA00000000001");
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    let fired = fired_actions(&events);
    assert_eq!(fired.len(), 1);
    assert!(
        matches!(fired[0].outcome, ActionOutcome::Skipped(ref reason) if reason.contains("unknown"))
    );
    assert!(engine.target().calls.is_empty());
}

#[test]
fn smart_single_press_off_ignores_task_running_and_unknown() {
    // OFF: TaskRunning is a no-op (toggle suppressed), Unknown stays a no-op,
    // while the other states keep toggling as before.
    for (state, expected_call, expected_outcome, expects_action) in [
        (
            SkydiveState::NotRunning,
            Some("start"),
            ActionOutcome::ListeningStarted,
            true,
        ),
        (
            SkydiveState::IdleNotListening,
            Some("start"),
            ActionOutcome::ListeningStarted,
            true,
        ),
        (
            SkydiveState::Listening,
            Some("stop"),
            ActionOutcome::ListeningStopped,
            true,
        ),
        (
            SkydiveState::TaskRunning,
            None,
            ActionOutcome::Skipped(String::new()),
            false,
        ),
        (
            SkydiveState::Unknown,
            None,
            ActionOutcome::Skipped(String::new()),
            false,
        ),
    ] {
        let mut engine = engine_with(FakeTarget::with_state(state));
        engine.set_smart_single_press(false);
        assert!(!engine.config().smart_single_press);
        let _tx = std_setup(&mut engine, "TXA00000000001");
        let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
        let fired = fired_actions(&events);
        assert_eq!(fired.len(), 1, "state {state:?}");
        assert_eq!(fired[0].action, AiAction::ToggleSkydiveListening);
        if expects_action {
            assert_eq!(fired[0].outcome, expected_outcome, "state {state:?}");
            assert_eq!(
                engine.target().calls,
                expected_call.into_iter().collect::<Vec<_>>(),
                "state {state:?}"
            );
        } else {
            assert!(
                matches!(fired[0].outcome, ActionOutcome::Skipped(_)),
                "state {state:?} must be skipped, got {:?}",
                fired[0].outcome
            );
            assert!(engine.target().calls.is_empty(), "state {state:?}");
        }
    }
}

#[test]
fn smart_single_press_task_stop_unconfirmed_is_reported() {
    let mut engine = engine_with(FakeTarget::with_state(SkydiveState::TaskRunning));
    engine.target_mut().stop_task_confirmed = false;
    let _tx = std_setup(&mut engine, "TXA00000000001");
    let events = engine.handle_button(lower_short("rx-1", TxSlot::Tx1, 1_000));
    let fired = fired_actions(&events);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].action, AiAction::ToggleSkydiveListening);
    assert!(matches!(fired[0].outcome, ActionOutcome::Unconfirmed(_)));
    assert_eq!(engine.target().calls, vec!["stop_task"]);
    assert_eq!(engine.target().state, SkydiveState::TaskRunning);
}

#[test]
fn volume_suppression_effective_requires_single_verified_skydive_tx() {
    let mut engine = default_engine();
    // No receiver connected: nothing to suppress.
    assert!(!engine.skydive_volume_suppression_effective());

    let tx = std_setup(&mut engine, "TXA00000000001");
    assert!(engine.skydive_volume_suppression_effective());

    // Master off: never arm.
    engine.set_master_enabled(false);
    assert!(!engine.skydive_volume_suppression_effective());
    engine.set_master_enabled(true);
    assert!(engine.skydive_volume_suppression_effective());

    // Normal-mode TX: never arm.
    engine.set_tx_mode(&tx, TxMode::Normal);
    assert!(!engine.skydive_volume_suppression_effective());
    set_skydive(&mut engine, &tx);
    assert!(engine.skydive_volume_suppression_effective());

    // A second connected receiver makes attribution ambiguous: never arm.
    connect_rx(&mut engine, "rx-2", Some("RX000000000002"));
    assert!(!engine.skydive_volume_suppression_effective());
}

// ---------------------------------------------------------------------
// M1 Wave 1: receiver-unit persistent consent, press-to-consent, listening
// time limit, telemetry, and the unified status model.
// ---------------------------------------------------------------------

const RX_HID: &str = r"\\?\HID#VID_2CA3&PID_4015&MI_03&Col01#7&1A2B3C4D&0&0000#{4d1e55b2}";
const CONSENT_UNIX_MS: u64 = 1_800_000_000_000;

/// Connect one HID-only receiver (no transmitter observation) with the
/// short press verified, as on the real zero-driver setup.
fn hid_only_engine(target: FakeTarget) -> Engine {
    let mut engine = engine_with(target);
    verify_short_and_double(&mut engine);
    connect_rx(&mut engine, RX_HID, None);
    engine
}

/// Run the whole press-to-consent flow and return the receiver-scope id.
fn consent_by_press(engine: &mut Engine, now_ms: u64) -> TxId {
    let events = engine.begin_press_to_consent(now_ms, CONSENT_UNIX_MS);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineEvent::PressToConsentStarted { .. })),
        "press-to-consent must start: {events:?}"
    );
    let events = engine.handle_button(rx_level_lower_short(RX_HID, now_ms + 10));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineEvent::ReceiverConsentGranted { .. })),
        "the press must grant consent: {events:?}"
    );
    TxId::receiver_scope(RX_HID).expect("receiver scope id")
}

fn feedback_reasons(events: &[EngineEvent]) -> Vec<Option<NoActionReason>> {
    events
        .iter()
        .filter_map(EngineEvent::feedback)
        .map(|feedback| feedback.reason)
        .collect()
}

#[test]
fn press_to_consent_first_press_grants_consent_and_never_fires_an_action() {
    let mut engine = hid_only_engine(FakeTarget::new());

    // Before consent: a press is seen, refused, and explained.
    assert_eq!(engine.press_readiness(), PressReadiness::NeedsConsent);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 500));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(
        feedback_reasons(&events),
        vec![Some(NoActionReason::NeedsConsent)]
    );
    assert!(engine.config().receiver_consents.is_empty());

    let events = engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    assert!(matches!(
        events.as_slice(),
        [EngineEvent::PressToConsentStarted { rx_instance_id, deadline_ms }]
            if rx_instance_id == RX_HID && *deadline_ms == 1_000 + PRESS_TO_CONSENT_TIMEOUT_MS
    ));
    assert_eq!(engine.press_readiness(), PressReadiness::ConsentPending);
    assert!(engine.press_to_consent_pending().is_some());

    // The first real press proves continuity and grants consent. It must not
    // reach the target, not even after the double-tap window elapses.
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 2_000));
    assert_eq!(events.len(), 1, "{events:?}");
    let EngineEvent::ReceiverConsentGranted {
        rx_instance_id,
        feedback,
    } = &events[0]
    else {
        panic!("expected consent event, got {events:?}");
    };
    assert_eq!(rx_instance_id, RX_HID);
    assert_eq!(feedback.kind, FeedbackKind::ConsentGranted);
    assert!(events[0].changes_persistent_config());
    assert!(fired_actions(&events).is_empty());
    assert!(fired_actions(&engine.tick(10_000)).is_empty());
    assert!(engine.target().calls.is_empty());
    assert!(engine.press_to_consent_pending().is_none());

    let consent = engine
        .config()
        .receiver_consent(RX_HID)
        .expect("consent stored");
    assert!(consent.button_control);
    assert_eq!(consent.consented_at_unix_ms, CONSENT_UNIX_MS);
    assert!(engine.receiver_button_control(RX_HID));
    assert_eq!(engine.press_readiness(), PressReadiness::Ready);

    // From the next press on, the button operates Skydive.
    let scope = TxId::receiver_scope(RX_HID).unwrap();
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 20_000));
    let fired = fired_actions(&events);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].tx_id, scope);
    assert_eq!(fired[0].outcome, ActionOutcome::ListeningStarted);
    assert_eq!(engine.target().calls, vec!["start"]);
    // Receiver consent never writes a per-TX profile.
    assert!(engine.config().tx_profiles.is_empty());
}

#[test]
fn a_bounce_right_after_the_consent_press_does_not_start_listening() {
    let mut engine = hid_only_engine(FakeTarget::new());
    engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    engine.handle_button(rx_level_lower_short(RX_HID, 2_000));

    let events = engine.handle_button(rx_level_lower_short(RX_HID, 2_000 + CONSENT_SETTLE_MS - 1));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(
        feedback_reasons(&events),
        vec![Some(NoActionReason::ConsentJustGranted)]
    );
    assert!(fired_actions(&engine.tick(10_000)).is_empty());
    assert!(engine.target().calls.is_empty());

    let events = engine.handle_button(rx_level_lower_short(RX_HID, 2_000 + CONSENT_SETTLE_MS));
    assert_eq!(fired_actions(&events).len(), 1);
}

#[test]
fn a_press_queued_before_the_consent_request_does_not_count() {
    let mut engine = hid_only_engine(FakeTarget::new());
    // The press happened before the user asked for consent and is still
    // queued in the adapter when the request starts.
    engine
        .adapter_mut()
        .push_event(AdapterEvent::Button(rx_level_lower_short(RX_HID, 900)));
    let events = engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    assert!(events
        .iter()
        .all(|event| !matches!(event, EngineEvent::ReceiverConsentGranted { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::PressToConsentStarted { .. })));
    assert!(engine.config().receiver_consents.is_empty());
    assert!(engine.press_to_consent_pending().is_some());
    assert!(engine.target().calls.is_empty());
}

#[test]
fn press_to_consent_is_refused_or_cancelled_when_continuity_cannot_be_proven() {
    // No receiver.
    let mut engine = default_engine();
    verify_short_and_double(&mut engine);
    let events = engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    assert!(matches!(
        events.as_slice(),
        [EngineEvent::PressToConsentRefused {
            refusal: ConsentRefusal::NoReceiver
        }]
    ));

    // Short press not verified for this receiver.
    let mut engine = default_engine();
    connect_rx(&mut engine, RX_HID, None);
    let events = engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    assert!(matches!(
        events.as_slice(),
        [EngineEvent::PressToConsentRefused {
            refusal: ConsentRefusal::CapabilityUnverified
        }]
    ));

    // Two receivers.
    let mut engine = hid_only_engine(FakeTarget::new());
    connect_rx(&mut engine, "rx-2", None);
    let events = engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    assert!(matches!(
        events.as_slice(),
        [EngineEvent::PressToConsentRefused {
            refusal: ConsentRefusal::MultipleReceivers
        }]
    ));

    // Individual transmitters are visible (Bulk access): presses are decided
    // per transmitter, so a receiver-unit consent is not offered.
    let mut engine = hid_only_engine(FakeTarget::new());
    report(
        &mut engine,
        RX_HID,
        None,
        vec![observation(
            RX_HID,
            None,
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let events = engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    assert!(matches!(
        events.as_slice(),
        [EngineEvent::PressToConsentRefused {
            refusal: ConsentRefusal::TransmittersVisible
        }]
    ));
    // ... and a transmitter that appears while waiting ends the request.
    let mut engine = hid_only_engine(FakeTarget::new());
    engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    report(
        &mut engine,
        RX_HID,
        None,
        vec![observation(
            RX_HID,
            None,
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 2_000));
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::PressToConsentCancelled {
            reason: ConsentCancelReason::TopologyChanged
        }
    )));
    assert!(engine.config().receiver_consents.is_empty());
    assert!(engine.target().calls.is_empty());

    // Pending requests end on: user cancel, timeout, a second receiver,
    // unplug, suspend, resume. A later press then grants nothing.
    type Ender = fn(&mut Engine) -> Vec<EngineEvent>;
    let enders: [(Ender, ConsentCancelReason); 6] = [
        (
            |engine| engine.cancel_press_to_consent(),
            ConsentCancelReason::UserCancelled,
        ),
        (
            |engine| engine.tick(1_000 + PRESS_TO_CONSENT_TIMEOUT_MS),
            ConsentCancelReason::TimedOut,
        ),
        (
            |engine| connect_rx(engine, "rx-2", None),
            ConsentCancelReason::TopologyChanged,
        ),
        (
            |engine| {
                engine.adapter_mut().disconnect_receiver(RX_HID);
                engine.poll()
            },
            ConsentCancelReason::TopologyChanged,
        ),
        (
            |engine| engine.on_system_suspend(),
            ConsentCancelReason::SleepResume,
        ),
        (
            |engine| engine.on_sleep_resume(),
            ConsentCancelReason::SleepResume,
        ),
    ];
    for (end, expected) in enders {
        let mut engine = hid_only_engine(FakeTarget::new());
        engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
        // Not yet expired one tick before the deadline.
        assert!(engine
            .tick(1_000 + PRESS_TO_CONSENT_TIMEOUT_MS - 1)
            .is_empty());
        let events = end(&mut engine);
        assert!(
            events.iter().any(|event| matches!(
                event,
                EngineEvent::PressToConsentCancelled { reason } if *reason == expected
            )),
            "expected {expected:?}, got {events:?}"
        );
        assert!(engine.press_to_consent_pending().is_none());
        let events = engine.handle_button(rx_level_lower_short(RX_HID, 100_000));
        assert!(events
            .iter()
            .all(|event| !matches!(event, EngineEvent::ReceiverConsentGranted { .. })));
        assert!(engine.config().receiver_consents.is_empty());
        assert!(engine.target().calls.is_empty());
    }

    // The upper button and a long press never count as the consent press.
    let mut engine = hid_only_engine(FakeTarget::new());
    engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    for raw in [
        raw_button(
            RX_HID,
            None,
            ButtonKind::UpperPowerRec,
            RawButtonAction::ShortPress,
            2_000,
        ),
        raw_button(
            RX_HID,
            None,
            ButtonKind::LowerLink,
            RawButtonAction::LongPress,
            2_100,
        ),
    ] {
        let events = engine.handle_button(raw);
        assert!(events
            .iter()
            .all(|event| !matches!(event, EngineEvent::ReceiverConsentGranted { .. })));
    }
    assert!(engine.config().receiver_consents.is_empty());
    assert!(engine.press_to_consent_pending().is_some());
}

#[test]
fn receiver_consent_survives_reconnect_sleep_resume_and_app_restart() {
    let mut engine = hid_only_engine(FakeTarget::new());
    let scope = consent_by_press(&mut engine, 1_000);

    // Receiver unplugged and plugged back in.
    engine.adapter_mut().disconnect_receiver(RX_HID);
    engine.poll();
    assert!(engine.receiver_button_control(RX_HID));
    connect_rx(&mut engine, RX_HID, None);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 10_000));
    assert_eq!(
        fired_actions(&events)
            .iter()
            .map(|fired| fired.outcome.clone())
            .collect::<Vec<_>>(),
        vec![ActionOutcome::ListeningStarted]
    );

    // Sleep and resume: the owned session is stopped for safety, the
    // consent stays.
    engine.on_system_suspend();
    let events = engine.on_sleep_resume();
    assert!(guard_events(&events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert!(engine.receiver_button_control(RX_HID));
    connect_rx(&mut engine, RX_HID, None);
    assert_eq!(engine.press_readiness(), PressReadiness::Ready);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 20_000));
    let fired = fired_actions(&events);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].tx_id, scope);
    assert_eq!(fired[0].outcome, ActionOutcome::ListeningStarted);

    // App restart: the saved configuration is loaded into a new engine.
    let json = engine.config().to_json_string().expect("serialize config");
    let restored = AppConfig::from_json_str(&json).expect("load config");
    assert!(restored.receiver_button_control(RX_HID));
    let mut restarted: Engine =
        BridgeEngine::new(MockReceiverAdapter::new(), FakeTarget::new(), restored);
    verify_short_and_double(&mut restarted);
    connect_rx(&mut restarted, RX_HID, None);
    let events = restarted.handle_button(rx_level_lower_short(RX_HID, 1_000));
    let fired = fired_actions(&events);
    assert_eq!(fired.len(), 1, "{events:?}");
    assert_eq!(fired[0].outcome, ActionOutcome::ListeningStarted);

    // The instance id's letter case does not matter for the consent key.
    let mut upper: Engine = BridgeEngine::new(
        MockReceiverAdapter::new(),
        FakeTarget::new(),
        restarted.config().clone(),
    );
    verify_short_and_double(&mut upper);
    let rx_upper = RX_HID.to_ascii_uppercase();
    connect_rx(&mut upper, &rx_upper, None);
    let events = upper.handle_button(rx_level_lower_short(&rx_upper, 1_000));
    assert_eq!(fired_actions(&events).len(), 1);

    // A different receiver has no consent.
    let mut other: Engine = BridgeEngine::new(
        MockReceiverAdapter::new(),
        FakeTarget::new(),
        restarted.config().clone(),
    );
    verify_short_and_double(&mut other);
    connect_rx(&mut other, "another-receiver", None);
    let events = other.handle_button(rx_level_lower_short("another-receiver", 1_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(other.press_readiness(), PressReadiness::NeedsConsent);
}

#[test]
fn only_an_explicit_switch_off_or_revoke_disables_a_consented_receiver() {
    let mut engine = hid_only_engine(FakeTarget::new());
    let scope = consent_by_press(&mut engine, 1_000);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 10_000));
    assert_eq!(fired_actions(&events).len(), 1);
    assert_eq!(engine.target().state, SkydiveState::Listening);

    // Switching off stops the session this receiver started and makes the
    // press a described no-op.
    let events = engine.set_receiver_button_control(RX_HID, false);
    assert!(events.iter().any(|event| matches!(
        event,
        EngineEvent::ReceiverButtonControlChanged { enabled: false, .. }
    )));
    assert!(events.iter().any(EngineEvent::changes_persistent_config));
    assert!(guard_events(&events)
        .iter()
        .any(|guard| guard_confirmed(guard)));
    assert_eq!(engine.press_readiness(), PressReadiness::ButtonControlOff);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 20_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);
    assert_eq!(
        feedback_reasons(&events),
        vec![Some(NoActionReason::ButtonControlOff)]
    );
    // The consent record is kept while switched off.
    assert!(engine.config().receiver_consent(RX_HID).is_some());

    // Switching back on needs no new press. `set_tx_mode` on the receiver
    // scope is the same switch.
    assert!(!engine.set_tx_mode(&scope, TxMode::Skydive).is_empty());
    assert!(engine.receiver_button_control(RX_HID));
    assert!(engine.config().tx_profiles.is_empty());
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 30_000));
    assert_eq!(fired_actions(&events).len(), 1);

    // Revoking removes the record; a press-to-consent is needed again, and
    // the switch alone can never create a consent.
    let events = engine.revoke_receiver_consent(RX_HID);
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::ReceiverConsentRevoked { .. })));
    assert!(engine.config().receiver_consent(RX_HID).is_none());
    assert!(engine.set_receiver_button_control(RX_HID, true).is_empty());
    assert!(engine.set_tx_mode(&scope, TxMode::Skydive).is_empty());
    assert!(engine.config().receiver_consents.is_empty());
    assert_eq!(engine.press_readiness(), PressReadiness::NeedsConsent);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 40_000));
    assert!(fired_actions(&events).is_empty());
}

#[test]
fn receiver_consent_does_not_override_per_transmitter_attribution() {
    // With transmitter observations (Bulk access), the legacy serial path
    // decides; the receiver consent neither fires nor is deleted.
    let mut engine = hid_only_engine(FakeTarget::new());
    consent_by_press(&mut engine, 1_000);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 10_000));
    assert_eq!(fired_actions(&events).len(), 1);
    assert_eq!(engine.target().state, SkydiveState::Listening);

    // A transmitter becomes visible: the receiver-scope session is stopped
    // because its button could no longer stop it.
    let events = report(
        &mut engine,
        RX_HID,
        None,
        vec![observation(
            RX_HID,
            None,
            TxSlot::Tx1,
            Some("TXA00000000001"),
        )],
    );
    assert!(guard_events(&events).iter().any(|guard| matches!(
        guard,
        GuardEvent::StopConfirmed {
            trigger: GuardTrigger::AttributionChanged,
            ..
        }
    )));
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 20_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(gate_denials(&events), vec![GateDenial::ModeIsNormal]);
    assert!(engine.config().receiver_consent(RX_HID).is_some());

    // Two receivers: still fail-closed even though one is consented.
    let mut engine = hid_only_engine(FakeTarget::new());
    consent_by_press(&mut engine, 1_000);
    connect_rx(&mut engine, "rx-2", None);
    assert_eq!(engine.press_readiness(), PressReadiness::MultipleReceivers);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 10_000));
    assert!(fired_actions(&events).is_empty());
    assert_eq!(
        feedback_reasons(&events),
        vec![Some(NoActionReason::MultipleReceivers)]
    );
}

#[test]
fn listening_time_limit_stops_the_app_owned_session_after_ten_minutes() {
    let mut engine = hid_only_engine(FakeTarget::new());
    consent_by_press(&mut engine, 1_000);
    assert_eq!(engine.config().max_listening_minutes, Some(10));
    assert_eq!(engine.listening_time_remaining_ms(), None);

    let start_ms = 60_000;
    engine.tick(start_ms);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, start_ms));
    assert_eq!(fired_actions(&events).len(), 1);
    assert_eq!(engine.listening_time_remaining_ms(), Some(600_000));

    // One millisecond before the limit nothing happens.
    let events = engine.tick(start_ms + 599_999);
    assert!(guard_events(&events).is_empty());
    assert_eq!(engine.target().calls, vec!["start"]);
    assert_eq!(engine.listening_time_remaining_ms(), Some(1));

    let events = engine.tick(start_ms + 600_000);
    let guards = guard_events(&events);
    assert_eq!(guards.len(), 1, "{events:?}");
    assert!(matches!(
        guards[0],
        GuardEvent::StopConfirmed {
            trigger: GuardTrigger::MaxDurationReached,
            ..
        }
    ));
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
    assert_eq!(engine.target().state, SkydiveState::IdleNotListening);
    assert!(!engine.stop_unconfirmed());
    assert_eq!(engine.listening_time_remaining_ms(), None);
    // Nothing more afterwards.
    assert!(guard_events(&engine.tick(start_ms + 700_000)).is_empty());
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
}

#[test]
fn listening_time_limit_warns_when_the_stop_is_not_confirmed_and_backs_off() {
    let mut target = FakeTarget::new();
    target.stop_confirmed = false;
    let mut engine = hid_only_engine(target);
    consent_by_press(&mut engine, 1_000);
    engine.tick(60_000);
    engine.handle_button(rx_level_lower_short(RX_HID, 60_000));
    assert_eq!(engine.target().calls, vec!["start"]);
    // The fake target only changes state on a confirmed call.
    engine.target_mut().state = SkydiveState::Listening;

    let limit_at = 60_000 + 600_000;
    let events = engine.tick(limit_at);
    let guards = guard_events(&events);
    assert_eq!(guards.len(), 1);
    assert!(guards[0].is_warning());
    assert_eq!(guards[0].trigger(), GuardTrigger::MaxDurationReached);
    assert!(engine.stop_unconfirmed());

    // No retry on every tick: the next attempt waits for the backoff.
    assert!(guard_events(&engine.tick(limit_at + 1_000)).is_empty());
    assert!(guard_events(&engine.tick(limit_at + MAX_DURATION_RETRY_INTERVAL_MS - 1)).is_empty());
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
    let events = engine.tick(limit_at + MAX_DURATION_RETRY_INTERVAL_MS);
    assert_eq!(guard_events(&events).len(), 1);
    assert_eq!(engine.target().calls, vec!["start", "stop", "stop"]);

    // The alert clears once listening is observed off.
    engine.target_mut().state = SkydiveState::IdleNotListening;
    engine.note_listening_observed(ListeningState::Off);
    assert!(!engine.stop_unconfirmed());
}

#[test]
fn listening_time_limit_never_touches_manual_sessions_and_can_be_disabled() {
    // A session the user started by hand is not owned and is never stopped.
    let mut engine = hid_only_engine(FakeTarget::with_state(SkydiveState::Listening));
    consent_by_press(&mut engine, 1_000);
    assert!(guard_events(&engine.tick(10_000_000)).is_empty());
    assert!(engine.target().calls.is_empty());

    // An app session that the user ended by hand, followed by a manual
    // session: the limit must not stop the manual one.
    let mut engine = hid_only_engine(FakeTarget::new());
    consent_by_press(&mut engine, 1_000);
    engine.tick(60_000);
    engine.handle_button(rx_level_lower_short(RX_HID, 60_000));
    engine.target_mut().state = SkydiveState::IdleNotListening;
    engine.note_listening_observed(ListeningState::Off);
    engine.target_mut().state = SkydiveState::Listening;
    assert!(guard_events(&engine.tick(10_000_000)).is_empty());
    assert_eq!(engine.target().calls, vec!["start"]);

    // Disabled limit.
    let mut engine = hid_only_engine(FakeTarget::new());
    consent_by_press(&mut engine, 1_000);
    engine.set_max_listening_minutes(None);
    engine.tick(60_000);
    engine.handle_button(rx_level_lower_short(RX_HID, 60_000));
    assert_eq!(engine.listening_time_remaining_ms(), None);
    assert!(guard_events(&engine.tick(100_000_000)).is_empty());
    assert_eq!(engine.target().calls, vec!["start"]);

    // A shorter limit applies to the running session too.
    engine.set_max_listening_minutes(Some(1));
    assert!(!guard_events(&engine.tick(100_000_001)).is_empty());
    assert_eq!(engine.target().calls, vec!["start", "stop"]);
}

#[test]
fn transmitter_telemetry_reaches_the_engine_and_is_cleared_with_the_link() {
    let mut engine = default_engine();
    engine
        .adapter_mut()
        .feed_duml_hex("rx-duml", IDENTITY_2TX, 10)
        .expect("feed identity");
    engine
        .adapter_mut()
        .feed_duml_hex("rx-duml", STATUS_2TX, 12)
        .expect("feed status");
    let events = engine.poll();
    let reported: Vec<TxTelemetry> = events
        .iter()
        .find_map(|event| match event {
            EngineEvent::TxTelemetry {
                rx_instance_id,
                telemetry,
            } if rx_instance_id == "rx-duml" => Some(telemetry.clone()),
            _ => None,
        })
        .expect("telemetry event from the status push");
    assert_eq!(reported.len(), 2);
    assert_eq!(engine.tx_telemetry_for_rx("rx-duml"), reported);
    let tx1 = *engine
        .tx_telemetry("rx-duml", TxSlot::Tx1)
        .expect("TX1 telemetry");
    assert_eq!(tx1.slot, TxSlot::Tx1);
    assert!(tx1.has_battery());
    assert!(engine.tx_telemetry("rx-duml", TxSlot::Tx2).is_some());
    // Telemetry never changes identity: the snapshot is unchanged.
    assert!(matches!(
        engine.attribution_for("rx-duml", TxSlot::Tx1),
        Some(TxAttribution::Verified { .. })
    ));

    // The same status again reports nothing new.
    engine
        .adapter_mut()
        .feed_duml_hex("rx-duml", STATUS_2TX, 13)
        .expect("feed status again");
    assert!(engine
        .poll()
        .iter()
        .all(|event| !matches!(event, EngineEvent::TxTelemetry { .. })));

    // A slot that disappears loses its telemetry.
    report(
        &mut engine,
        "rx-duml",
        None,
        vec![observation(
            "rx-duml",
            None,
            TxSlot::Tx1,
            Some("TX100000000001"),
        )],
    );
    assert!(engine.tx_telemetry("rx-duml", TxSlot::Tx1).is_some());
    assert!(engine.tx_telemetry("rx-duml", TxSlot::Tx2).is_none());

    // Telemetry of an unknown receiver is ignored; resume and unplug clear it.
    engine
        .adapter_mut()
        .push_event(AdapterEvent::TransmitterTelemetry {
            rx_instance_id: "not-connected".to_string(),
            telemetry: vec![tx1],
        });
    engine.poll();
    assert!(engine.tx_telemetry_for_rx("not-connected").is_empty());
    engine.on_sleep_resume();
    assert!(engine.tx_telemetry_for_rx("rx-duml").is_empty());
}

#[test]
fn status_sentence_matches_what_a_press_actually_does() {
    // For each Skydive state and smart-press setting: the status derived
    // from the engine's facts must agree with the outcome of a real press.
    for smart in [true, false] {
        for state in [
            SkydiveState::NotRunning,
            SkydiveState::IdleNotListening,
            SkydiveState::Listening,
            SkydiveState::TaskRunning,
            SkydiveState::Unknown,
        ] {
            let mut engine = hid_only_engine(FakeTarget::with_state(state));
            engine.set_smart_single_press(smart);
            consent_by_press(&mut engine, 1_000);
            let status = derive_bridge_status(&StatusFacts {
                readiness: engine.press_readiness(),
                skydive: state,
                launch_shortcut_configured: true,
                smart_single_press: smart,
                dry_run: false,
                stop_unconfirmed: engine.stop_unconfirmed(),
                skydive_permission_required: false,
                skydive_mic_active: None,
            });
            let events = engine.handle_button(rx_level_lower_short(RX_HID, 10_000));
            let fired = fired_actions(&events);
            assert_eq!(fired.len(), 1, "state {state:?} smart {smart}");
            let feedback = events
                .iter()
                .find_map(EngineEvent::feedback)
                .expect("every press yields feedback");
            assert!(!feedback.message_ja.is_empty());
            let context = format!("state {state:?} smart {smart}: {status:?}");
            match &fired[0].outcome {
                ActionOutcome::ListeningStarted => {
                    assert!(
                        matches!(
                            status.next_press,
                            NextPress::StartListening | NextPress::LaunchAndStartListening
                        ),
                        "{context}"
                    );
                    assert_eq!(status.state, BridgeVisualState::Ready, "{context}");
                    assert_eq!(feedback.kind, FeedbackKind::Done);
                }
                ActionOutcome::ListeningStopped => {
                    assert_eq!(status.next_press, NextPress::StopListening, "{context}");
                    assert_eq!(status.state, BridgeVisualState::Listening, "{context}");
                    assert_eq!(feedback.kind, FeedbackKind::Done);
                }
                ActionOutcome::TaskStopped => {
                    assert_eq!(status.next_press, NextPress::StopTask, "{context}");
                    assert_eq!(status.state, BridgeVisualState::TaskRunning, "{context}");
                    assert_eq!(feedback.kind, FeedbackKind::Done);
                }
                ActionOutcome::Skipped(_) => {
                    assert_eq!(status.next_press, NextPress::Nothing, "{context}");
                    assert_ne!(status.state, BridgeVisualState::Ready, "{context}");
                    assert_eq!(feedback.kind, FeedbackKind::NothingDone);
                    assert!(feedback.message_ja.contains("何もしませんでした"));
                    assert!(feedback.reason.is_some());
                }
                other => panic!("unexpected outcome {other:?} ({context})"),
            }
        }
    }

    // Receiver-side reasons: a press that is refused is never shown green.
    let mut engine = hid_only_engine(FakeTarget::new());
    let facts = |engine: &Engine| StatusFacts {
        readiness: engine.press_readiness(),
        skydive: SkydiveState::IdleNotListening,
        launch_shortcut_configured: true,
        smart_single_press: true,
        dry_run: false,
        stop_unconfirmed: engine.stop_unconfirmed(),
        skydive_permission_required: false,
        skydive_mic_active: None,
    };
    let status = derive_bridge_status(&facts(&engine));
    assert_ne!(status.state, BridgeVisualState::Ready);
    assert_eq!(status.next_press, NextPress::Nothing);
    engine.begin_press_to_consent(1_000, CONSENT_UNIX_MS);
    assert_eq!(
        derive_bridge_status(&facts(&engine)).next_press,
        NextPress::GrantConsent
    );
    engine.handle_button(rx_level_lower_short(RX_HID, 2_000));
    assert_eq!(
        derive_bridge_status(&facts(&engine)).state,
        BridgeVisualState::Ready
    );
    engine.set_master_enabled(false);
    assert_eq!(engine.press_readiness(), PressReadiness::Paused);
    assert_eq!(
        derive_bridge_status(&facts(&engine)).state,
        BridgeVisualState::Inactive
    );
}

#[test]
fn unconfirmed_press_stop_raises_the_red_alert_until_cleared() {
    let mut target = FakeTarget::with_state(SkydiveState::Listening);
    target.stop_confirmed = false;
    let mut engine = hid_only_engine(target);
    consent_by_press(&mut engine, 1_000);
    let events = engine.handle_button(rx_level_lower_short(RX_HID, 10_000));
    let feedback = events
        .iter()
        .find_map(EngineEvent::feedback)
        .expect("feedback");
    assert_eq!(feedback.kind, FeedbackKind::Warning);
    assert!(engine.stop_unconfirmed());
    let status = derive_bridge_status(&StatusFacts {
        readiness: engine.press_readiness(),
        skydive: SkydiveState::Listening,
        launch_shortcut_configured: true,
        smart_single_press: true,
        dry_run: false,
        stop_unconfirmed: engine.stop_unconfirmed(),
        skydive_permission_required: false,
        skydive_mic_active: None,
    });
    assert_eq!(status.state, BridgeVisualState::StopUnconfirmedAlert);

    engine.acknowledge_stop_unconfirmed();
    assert!(!engine.stop_unconfirmed());
}
