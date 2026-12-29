# Architecture

Skydive Mic Bridge is a Rust workspace of six crates. The domain layer (`smb-core`) is OS-independent and pure logic; Windows-specific hardware access lives in `smb-dji`, `smb-skydive`, `smb-skydive-helper`, and `smb-app`; `smb-diag` is a read-only diagnostic CLI. The shipped application is a **single file, `smb-app.exe`**: the minimal Skydive-control helper is embedded in it (started as `smb-app.exe --skydive-helper ...` by the app itself when elevated control is needed), and `smb-skydive-helper.exe` is only an optional single-shot CLI for development and diagnostics.

The bridge never mutates hardware. Its job is to turn **observations** (HID reports, optional passive Bulk pushes) into **one narrowly-scoped action** on a single configured target (Skydive), and to refuse to act whenever the observation cannot be safely attributed or the target state is uncertain.

## Crate composition

| Crate | OS | Responsibility | Key modules |
| --- | --- | --- | --- |
| `smb-core` | independent | Domain types and pure logic | `safety` (allowlist), `identity` (TX IDs and resolver), `mode` (Normal/Skydive, `ModeGate`), `event` (normalized button events), `gesture` (`GestureRecognizer`), `capabilities` (`CapabilityMatrix`), `target` (`ActionTarget`, `SkydiveState`, `ListenGuard`), `config` (`AppConfig`), `volume_suppression` (`VolumeSuppressionGate`) |
| `smb-dji` | Windows calls behind `#[cfg(windows)]` | DJI receiver access and read-only protocol | `duml` (DUML v1/v2 framing and passive decoders), `adapter` (`ReceiverAdapter`, `MockReceiverAdapter`), `engine` (`BridgeEngine`), `bulk` (WinUSB passive Bulk, `probe_bulk_access`), `live` (`LiveReceiverAdapter`, HID COL01 reader) |
| `smb-skydive` | Windows calls behind `#[cfg(windows)]` | Target application control | `uia` (`SkydiveUiBackend`, `WindowsSkydiveUia`), `shortcut` (`ShortcutSpec`, `ShortcutSender`, `SendInput`), `controller` (`SkydiveController`), `helper_ipc` (secure named pipe server/client, handshake, parent watch), `helper_backend` (`HelperBackedSkydiveUi`, `HelperStatus`, `HelperEnableOutcome`) |
| `smb-skydive-helper` | Windows | Implementation of the minimal Skydive-control helper only (the background mode embedded in `smb-app.exe --skydive-helper`, plus the optional single-shot CLI) | `cli` (single-shot `snapshot` / `invoke mic` / `invoke stop` / `serve-pipe` / `--self-check`), `run`, `report`, `lib`, `selfcheck`, `serve_pipe` (pipe server loop), `main`. Direct dependencies: `serde`, `serde_json`, `smb-core`, `smb-skydive` only (`windows` comes in transitively through `smb-skydive`; no `wry`/WebView2, no HID, no network, no file writes) |
| `smb-app` | Windows | Tray-resident GUI and runtime; also hosts the embedded helper mode (`--skydive-helper`) | `model`, `storage`, `autostart`, `runtime`, `wiring`, `bridge` (page contract), `ui`, `tray`, `volume_hook`, `icon`, `shell_state`, `lib`, `main` (`main.rs` branches on `--skydive-helper` first and runs `smb_skydive_helper::serve_pipe::serve` only) |
| `smb-diag` | Windows | Read-only diagnostics CLI | `probe`, `watch-hid`, `probe-skydive`, `watch-bulk`, `export-report` |

Important type-level constraints:

- `ReceiverAdapter::transmit` accepts only `&AllowlistedCommandFrame` (`smb-core::safety`). Its fields are private and it can only be constructed for an allow-listed, frame-transmitting command (`AllowedReadOnlyCommand::DumlV2GetVersion`). `PassiveListenOnly` never transmits.
- `ReceiverAdapter::volume_suppression_gate()` defaults to `None`. Only `LiveReceiverAdapter` returns `Some(gate)`; `MockReceiverAdapter` (used by `--self-check`, tests, and mock fallback) cannot install a keyboard hook.

## Six-stage pipeline

```mermaid
flowchart LR
    S1["1. ReceiverAdapter<br/>HID COL01 / passive Bulk / Mock"] -->|"RawButtonEvent, RxEvent, TxObservation"| S2["2. TX identity & state<br/>TxIdentityResolver, observations"]
    S2 -->|"TxAttribution<br/>Verified / Ambiguous / Unknown"| S3["3. Normalized event<br/>NormalizedButtonEvent<br/>(rx, attribution, button, action, evidence)"]
    S3 --> S4["4. Mode gate<br/>ModeGate<br/>master && Verified && Skydive && capability"]
    S4 --> S5["5. Gesture recognition<br/>GestureRecognizer<br/>short / double (opt-in), cancellable"]
    S5 -->|"GestureAction"| S6["6. ActionTarget<br/>BridgeEngine -> SkydiveController"]
    S6 --> T["Skydive<br/>UI Automation / launch shortcut"]
```

### Stage 1 — ReceiverAdapter (observation only)

- **Zero-driver HID** (`smb-dji::live`): selects collections with DJI VID `2CA3`, Consumer Control Usage Page `0x000C` / Usage `0x0001`, and an input descriptor containing Volume Increment (`0x00E9`). It opens them with `GENERIC_READ`, shared access and overlapped I/O. Once a report arrives, `HidP_GetUsages` reads the active usages. Only a rising edge becomes an action candidate. Reports without the Volume Increment field and reports the parser rejects leave the held state alone. [Microsoft HID usage parser](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/hidpi/nf-hidpi-hidp_getusages)
- **Passive WinUSB Bulk** (`smb-dji::bulk`): only started when `probe_bulk_access()` returns `BulkAccessStatus::Ready(interface)`. It reads Bulk IN passively and may send at most one allow-listed Get version request per session. When the interface is not bound, no driver call is made; the app states the limitation honestly. A Bulk error never fabricates a receiver disconnect.
- **MockReceiverAdapter**: deterministic in-memory adapter for tests, `--self-check`, and fallback.

Each adapter yields adapter events: receiver connected/disconnected, `RawButtonEvent` (RX-level press), and TX observations (14-character hardware serial, slot, battery, audio routing) when Bulk is available.

### Stage 2 — TX identity and state

- `TxId::HardwareSerial(String)` is the stable identity, derived from the 14-character ASCII serial observed via Bulk.
- `TxId::ManualBinding(String)` is an explicit, user-approved binding for zero-driver single-unit operation.
- `TxId::ReceiverScope(String)` stands for "any transmitter linked to this consented receiver". It claims no transmitter identity; it exists only while the receiver has a persistent consent record and no TX observation (see *Receiver-unit persistent consent*).
- Slot number or connection order is **never** used to infer identity.
- The engine keeps the latest `TxObservation` list and exposes `attributions()` and `attribution_for(rx, slot)`.

### Stage 3 — Normalized event

`NormalizedButtonEvent` carries the receiver instance ID, the `TxAttribution`, the `ButtonKind` (`LowerLink`, `UpperPowerRec`, `Unknown`), the `RawButtonAction`, a timestamp, and the `EventEvidence` (`Hid`, `RawInput`, `DumlPush`, `Mock`).

### Stage 4 — Mode gate

`ModeGate` passes an event only when:

1. the master switch is enabled,
2. the attribution is `Verified { tx_id }`,
3. `config.tx_mode(tx_id) == TxMode::Skydive`, and
4. the required capability (e.g. `lower_short_press`) is `Verified`.

Everything else is dropped or reported without action.

### Stage 5 — Gesture recognition

`GestureRecognizer` (window default 350 ms, configurable 150–800 ms):

- `UpperPowerRec`, `Unknown`, and `LongPress` **never** fire an AI action.
- When double press is supported (`lower_double_press == Verified`, enabled only after the user confirms it on real hardware), the first press waits for the window to expire; a second press inside the window emits only `StopSkydiveTask`, and expiry emits `ToggleSkydiveListening`.
- When double press is not verified, only short press is recognised.
- Pending gestures are cancelled immediately on RX detach, TX loss, sleep resume, or mode change (`EngineEvent::GestureCancelled { reason, count }`).

### Stage 6 — ActionTarget

`BridgeEngine<T, A>` runs the pipeline and calls the target. `SkydiveController` binds the `ActionTarget` trait to Skydive through UI Automation and an optional launch shortcut (default `Ctrl+Shift+Space`, user changeable or removable). In `DryRun` mode the controller reads state and logs intent but performs no real operation.

## State machine

```mermaid
stateDiagram-v2
    [*] --> NotRunning
    NotRunning --> IdleNotListening: ToggleSkydiveListening (launch shortcut set)
    NotRunning --> NotRunning: no shortcut configured (report error)
    IdleNotListening --> Listening: ToggleSkydiveListening
    Listening --> IdleNotListening: ToggleSkydiveListening
    Listening --> TaskRunning: task starts (observed)
    IdleNotListening --> TaskRunning: task starts (observed)
    TaskRunning --> IdleNotListening: smart_single_press=ON -> stop_task()
    TaskRunning --> TaskRunning: smart_single_press=OFF -> no-op
    Listening --> NotRunning: user/Skydive closes
    IdleNotListening --> NotRunning: user/Skydive closes
    TaskRunning --> Unknown: state cannot be proven
    NotRunning --> Unknown: state cannot be proven
    IdleNotListening --> Unknown: state cannot be proven
    Listening --> Unknown: state cannot be proven
    Unknown --> Unknown: always no-op
```

Rules:

| Current state | `ToggleSkydiveListening` with `smart_single_press = ON` | with `smart_single_press = OFF` |
| --- | --- | --- |
| `NotRunning` | Launch via configured shortcut, else report error | same |
| `IdleNotListening` | `start_listening()` | same |
| `Listening` | `stop_listening()` | same |
| `TaskRunning` | `stop_task()` ("Stop Skydive") | **no-op** |
| `Unknown` | **no-op** | **no-op** |

`TargetResult` is `Confirmed`, `Unconfirmed(String)` or `Rejected(String)`. An unconfirmed stop leaves the `ListenGuard` ownership in place and emits a warning rather than claiming success.

## Fail-closed attribution rules

For an RX-level `RawButtonEvent` (COL01 has no TX ID), `attribution_for_rx_level(rx)` returns `Ambiguous` whenever any of the following holds:

- the number of connected receivers is not exactly 1,
- there is no TX observation for this RX **and** neither a receiver consent nor an RX manual binding,
- there is more than one TX observation,
- the observations belong to a different RX instance,
- the resolver is not `Verified` with a 14-character serial.

**RX manual binding** (`register_rx_manual_binding`) is accepted only when exactly one RX is connected and zero TX observations exist for it. The synthetic identity is `TxId::ManualBinding("<rx>:<label>")`. It is revoked automatically (cancelling pending gestures and emitting `ManualBindingsRevoked { count }`) on:

- RX connect/reconnect or a second RX appearing,
- RX disconnect,
- a topology refresh that yields TX observations,
- sleep resume,
- application exit,
- explicit user clear.

The UI shows an attribution-risk confirmation before manual registration. When attribution is `Ambiguous`, the event is logged with its reason and no action is taken.

### Receiver-unit persistent consent (M1)

The zero-driver HID press carries no transmitter identity, so the unit the user can actually consent to is the **receiver**. `AppConfig::receiver_consents` stores one `ReceiverConsent { button_control, consented_at_unix_ms, display_name }` per receiver, keyed by `receiver_consent_key(rx_instance_id)` (the single place that derives the key: trimmed, ASCII-lower-cased instance id).

- **Creation — press-to-consent only.** `BridgeEngine::begin_press_to_consent(now_ms, consent_unix_ms)` first drains the adapter queue (a press made before the request cannot count), then waits up to `PRESS_TO_CONSENT_TIMEOUT_MS` (60 s) for a real `LowerLink` short press from the single connected receiver. That press is consumed before the gesture recognizer: it emits `ReceiverConsentGranted` and never an `Action`. Further presses within `CONSENT_SETTLE_MS` (1.5 s) are ignored so a bounce cannot start listening. The request is refused unless exactly one receiver is connected, `LowerShortPress` is `Verified` and no individual TX is observed, and it ends on cancel, timeout, any receiver connect/disconnect, suspend/resume and exit.
- **Lifetime.** The record is **not** removed by application restart, sleep/resume or re-plugging the receiver. Only `set_receiver_button_control(rx, false)` (switch off, record kept) and `revoke_receiver_consent(rx)` (record removed) disable it; the switch can never create a record. Events that change the stored configuration report `EngineEvent::changes_persistent_config() == true` and the runtime saves immediately.
- **Attribution.** With exactly one receiver, zero TX observations and a consent record, an RX-level press is `Verified { TxId::ReceiverScope(key) }`. Its mode comes only from `AppConfig::effective_mode` (the consent switch), never from `tx_profiles`. As soon as TX observations exist (Bulk access), the per-TX serial rules above apply unchanged; a listening session started under the receiver scope is then stopped by the guard (`GuardTrigger::AttributionChanged`) because its button could no longer stop it. The consent record itself is kept.
- A DJI receiver outside the hardware-verified IDs (`2CA3:4015` and `2CA3:4011`) can only use the receiver-level HID consent path. It requires one receiver, no TX observations, and a physical HID press to grant permission. The legacy manual binding cannot bypass that permission.

### Listening time limit, telemetry and status (M1)

- **PC-side listening limit.** `AppConfig::max_listening_minutes` (`Some(10)` by default, `None`/`0` disables, missing in old files → 10). `BridgeEngine::tick` measures the app-owned session on the engine clock and, at the limit, lets the `ListenGuard` stop it (`GuardTrigger::MaxDurationReached`): `StopConfirmed`, or `StopUnconfirmed` (warning) with a retry no sooner than `MAX_DURATION_RETRY_INTERVAL_MS` (30 s). Sessions the app did not start are never touched; the runtime feeds each UI observation into `note_listening_observed` so an ended session releases ownership.
- **Telemetry.** `AdapterEvent::TransmitterTelemetry` → `EngineEvent::TxTelemetry` → `BridgeEngine::tx_telemetry(rx, slot)` carries `smb_core::telemetry::TxTelemetry` separately from `TxObservation`; it never influences identity. It is cleared when the slot disappears, on receiver connect/disconnect and on resume. The raw battery gauge direction is unverified, so it is shown as a raw value, never as a level or percentage.
- **Status model.** `smb_core::status::derive_bridge_status(&StatusFacts)` maps `BridgeEngine::press_readiness()` + the observed `SkydiveState` to one of six `BridgeVisualState`s (Ready/green, Listening/blue, TaskRunning/purple, Inactive/grey, NeedsAttention/yellow, StopUnconfirmedAlert/red) and a plain-language "what happens if I press now" sentence. The single-press decision uses the same table as the engine (`plan_single_press`). Every press event carries a `PressFeedback`; a press that deliberately did nothing has a typed `NoActionReason` with a Japanese sentence.
- **Confirmation wait.** `SkydiveController` re-reads the UI after an Invoke or the launch shortcut according to `SettlePolicy` (after a stop: every 100 ms for at most 2.5 s; after a start or the launch shortcut: every 200 ms for at most 6 s; tests inject `SettlePolicy::immediate()` or a no-op sleeper with a test clock). Waiting is read-only; an operation is never issued twice. Elements are recognized by `SkydiveElement::identify` (recorded `AutomationId` first, exact English name as fallback, contradiction → no match); the shipped id table is empty until ids are recorded from a real window.

## Capability matrix

`CapabilityMatrix` tracks `SupportState` (`Verified`, `Unsupported`, `Unverified`) for:

- `tx_unique_id`, `per_tx_attribution`
- `lower_short_press`, `lower_double_press`, `lower_long_press`
- `battery_telemetry`, `audio_mode_telemetry`

The live adapter announces a receiver after confirming its HID descriptor. The app then checks that every connected receiver has the DJI VID before enabling `lower_short_press`. This capability lets a compatible receiver enter the permission flow. The engine separately checks consent and attribution before taking any action. It recalculates capability during topology events before handling subsequent events from the same batch. The persisted user setting `double_press_verified` (default `false`) controls the separate double-press capability.

## VolumeSuppressionGate

`smb_core::volume_suppression::VolumeSuppressionGate` is a lock-free (atomics only) single-pulse gate:

| Element | Behaviour |
| --- | --- |
| Window | 120 ms by default (`DEFAULT_VOLUME_SUPPRESSION_WINDOW_MS`), inclusive deadline |
| `set_policy(suppress_enabled, master_enabled, skydive_effective)` | Disarms immediately if any input is `false` |
| `arm(now_ms)` | Arms only if the policy is eligible; records the time for LL-before-HID observation |
| `should_suppress_volume_up(now_ms)` | Returns `true` **at most once** within the window (CAS consumption), otherwise `false`; counts unarmed Volume-Up events |
| `eligible()` | `suppress_dji_volume_up && master_enabled && skydive_effective` (suppression is automatic with no setting: `suppress_dji_volume_up` and the master input are always on in the app) |

`skydive_volume_suppression_effective()` is true only when: exactly one RX is connected, attribution is `Verified`, `tx_mode == Skydive`, and the `ModeGate` evaluates the `LowerShortPress` capability as allowed.

Runtime wiring:

1. `LiveReceiverAdapter` calls `gate.arm(monotonic_now_ms())` on a decoded Volume Increment rising edge, before queuing the event.
2. `RuntimeWorker::refresh_volume_suppression()` recomputes the policy after construction, config changes, every command, and every tick. It installs `VolumeUpHook` only when `suppress_dji_volume_up && skydive_effective` (suppression is automatic with no setting and the master input is always on in the app, so this reduces to "Skydive can be operated": consented receiver connected and control ON), the adapter provided a gate, and shutdown has not begun; otherwise it removes the hook.
3. `VolumeUpHook` (`smb-app::volume_hook`, Windows only) runs a dedicated thread `smb-volume-hook` with `PeekMessageW(PM_NOREMOVE)` before `SetWindowsHookExW(WH_KEYBOARD_LL, ...)`. The callback acts only on `code == HC_ACTION`, `WM_KEYDOWN`, and `vkCode == VK_VOLUME_UP (0xAF)`; everything else is immediately passed to `CallNextHookEx`. On a gated press it returns `LRESULT(1)`; the decision is a single atomic check with no locks or blocking.
4. Stopping posts `WM_QUIT` to the hook thread, joins it, and the thread calls `UnhookWindowsHookEx` after its message loop exits. `Drop` also stops the hook. The `Shutdown` command sets `shutting_down = true`, stops the hook with a log entry, then calls `on_app_exit()`.

LL-before-HID ordering is observed without blocking: if an unarmed `VK_VOLUME_UP` arrives within 50 ms of arming, the gate records it (`ll_before_hid`, `last_ll_before_hid_gap_ms`), and the runtime logs the statistics diff.

## ActionTarget extension points

`smb_core::target::ActionTarget`:

```rust
pub trait ActionTarget {
    type State;
    fn name(&self) -> &str;
    fn state(&self) -> Self::State;
    fn listening_state(&self, state: Self::State) -> ListeningState;
    fn is_task_running(&self, _state: Self::State) -> bool { false }
    fn start_listening(&mut self) -> TargetResult;
    fn stop_listening(&mut self) -> TargetResult;
    fn stop_task(&mut self) -> TargetResult;
}
```

`BridgeEngine` is generic over `T: ActionTarget`, so a different target (another voice application, a media controller, an automation hook) can be integrated by implementing this trait. `SkydiveController` is one implementation; it overrides `is_task_running` via `SkydiveState::is_task_running()`. Keep target-specific UI logic out of `smb-core`.

## Runtime model (`smb-app`)

- `RuntimeWorker<A, T, P>` owns `BridgeEngine<T, A>`, config persistence, the autostart backend, and the UI callback.
- A 200 ms tick drains adapter events, runs `engine.tick(now_ms)` and refreshes the volume-suppression policy. A snapshot is built and published only when what the window shows changed (`RuntimeWorker::publish_key`, `SnapshotPublisher`); an idle worker publishes nothing.
- **The Skydive UI is not read on a timer.** Reading it goes through the UI thread of `Skydive.exe`, which also serves its global input hook. Once per second the worker reads only the `LightSignal` (process list, top-level window list, capture session — local reads that never call into `Skydive.exe`, always by the medium-integrity reader even while the helper is connected). The UI is read (`SkydiveUiBackend::snapshot`, through the helper when connected) only when that signal or the helper connection changed (`ObserveSchedule`: once 250 ms after the change and once more 1.5 s after the last change), on a button press / explicit command, and right after the helper connects. While nothing changes that is zero reads. A helper that went away is noticed by its process handle on every poll and by one `ping` after 30 s of silence (`HELPER_PING_INTERVAL`).
- **One read is two cross-process calls per recognised window** (`ElementFromHandle` + `FindAllBuildCache` with every property in an `IUIAutomationCacheRequest`; at most `MAX_UIA_ELEMENTS` = 200 elements, more marks the read incomplete). Behind the integrity barrier (`integrity::uia_out_of_reach`) UI Automation is not attempted at all and the windows are recorded without elements. All UI work runs with the calling thread Per-Monitor-V2 DPI aware (`PerMonitorDpiScope`): in a thread that is not, every step from a top-level window to its children waited about 4 s inside `win32u!NtUserTransformRect` on the development machine (Windows 11 build 26300) and slowed the windows of all other processes about 40× while it waited. `smb-skydive-helper.exe` and `smb-diag.exe` have no DPI manifest (the embedded helper mode runs inside `smb-app.exe` and uses its manifest).
- The confirming wait after an operation (`SettlePolicy`) is bounded by real time, not by a number of reads: 2.5 s after a stop (`production`), 6 s after a start or the launch shortcut (`listening_start`; Skydive shows "Starting voice…" for 2.5–4 s first).
- A start that ends `Unconfirmed` is remembered by the engine for `LATE_START_CONFIRM_MS` (15 s). When listening is then observed on, `note_listening_observed` gives the `ListenGuard` ownership from the time of the press and emits `ListeningStartConfirmedLate`, whose feedback replaces the warning. While the last read is `Unknown` without being UIPI-blocked (a screen in transition, which the `LightSignal` may not show), the worker re-reads once a second for at most 20 s. For the first 2.5 s of such a spell (`TRANSITION_GRACE_MS`) the published snapshot keeps the last settled state (`RuntimeWorker::displayed_skydive`), so a transition animation does not flash the "cannot read" status; `observed_skydive` and every operation use the real read.
- **Stop targets.** The task pill's unique usable Stop takes precedence, including while its title is being rendered. When the pill has no Stop or is absent, the composer can provide a usable Stop even alongside a ready idle Mic. With neither a pill nor a composer Stop, the named Close and Mic alternatives require no ready idle Mic. `StateDetail::stop_via` records the target for the Invoke planner to verify in a fresh snapshot. Automated tests cover the transition rules. On 2026-12-29, hardware tests with Mobile RX `2CA3:4011` confirmed both the task pill and composer Stop actions in v1.0.0. The alternate composer layouts still need hardware checks.
- **One switch.** The app offers only "下ボタンで Skydive を操作" (receiver button control / TX mode). `RuntimeWorker::new` forces `AppConfig::master_enabled = true` and a reloaded file cannot clear it; `ModeGate`'s master input stays in `smb-core` but is never off in the app, so the "paused" status is not reachable.
- `smb-dji::live` does not poll PnP. The Bulk worker looks the interface up once and, when it is not bound to WinUSB or absent, sleeps until a device change is reported (`ReceiverAdapter::refresh_devices` from `WM_DEVICECHANGE`, a receiver opened, a reader ended). The HID lookup runs on the same wake-up and otherwise every 5 s, and does not reopen collections it already knows. After binding WinUSB to MI_04 while the app is running, replug the receiver (or restart the app) so the change is reported.
- `wiring::spawn_gui_worker_live` uses `LiveReceiverAdapter` (with a shared `VolumeSuppressionGate`), `master_enabled = true`, `dry_run = false`, `ExecutionMode::Live`. If the live adapter fails to start, it falls back to the mock adapter with a startup notice.
- `wiring::spawn_gui_worker` is the mock/dry-run path used by `--self-check` and tests; its gate is always `None`.
- The dashboard is a Win32 window (`SkydiveMicBridgeDashboard`) filled by one WebView2 control (`wry`). The page (`crates/smb-app/assets/`) is embedded in the binary; navigation, new windows, downloads and drag-and-drop are blocked, and its CSP allows no remote resources. `WM_CLOSE` hides the window to the tray; exit is the "安全終了" button, the tray menu, or session end.
- `bridge.rs` is the whole page contract: `UiModel` (Rust → page, pushed only when it changes) and `UiAction` (page → Rust). `bridge::decide` validates every action against the current snapshot, so confirmation and identity rules do not depend on the page.
- The Skydive backend on the worker thread is `HelperBackedSkydiveUi` (wrapped by `wiring::WorkerUia`). It holds the named-pipe server and a local `WindowsSkydiveUia` reader: `snapshot()` falls back to the local reader while the helper is disconnected (so UIPI block, WASAPI microphone state and `has_task_window` are always collected at normal privilege), while `start_listening()` / `stop_listening()` / `stop_task()` return `UiError::Blocked(SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA)` with no side effect unless the helper is connected. `Drop` (and `Shutdown`, `DisableSkydiveHelper`) sends `Shutdown` and disconnects, so no elevated helper is left behind.
- `RuntimeCommand::EnableSkydiveHelper` runs the blocking UAC/connect wait on the worker thread (never the UI thread). The worker first publishes a `skydive_helper.status = "starting"` snapshot (`begin_command`), then maps the `HelperEnableOutcome` (`Connected` / `Cancelled` / `NotFound` / `Rejected` / `Failed`) to a log entry and the `skydive_helper.detail_ja` guidance, clears/keeps `helper_notice`, and re-observes Skydive immediately. `DisableSkydiveHelper` sends `Shutdown` and re-observes.
- `StatusFacts.skydive_permission_required = uipi_blocked && !helper_connected`. When true, `derive_bridge_status` yields the yellow `NeedsAttention` state with `Attention::AllowSkydiveControl` and `NextPress::Nothing`, and `refine_target_refusal` returns `NoActionReason::SkydivePermissionRequired` for a press that would otherwise act. `skydive_mic_active = capture.active()` is carried through as `Option<bool>` (WASAPI measured; `None` shown as "未確認").
- `UiModel` DTO adds `skydive_helper { status, pid, detail_ja }`, `skydive_permission_required`, `skydive_mic_active`, and the page actions `enable_skydive_helper` / `disable_skydive_helper` (validated by `bridge::decide` against the helper state: enable only from disconnected/error, disable only from connected).
- WebView2 user data lives under `%LOCALAPPDATA%\SkydiveMicBridge\WebView2`.
- Config is stored atomically at `%LOCALAPPDATA%\SkydiveMicBridge\config.json`. Unknown or older JSON missing new fields deserialises with safe defaults (`smart_single_press = true`, `suppress_dji_volume_up = true`, `auto_start = false`, `double_press_verified = false`). An explicit legacy `suppress_dji_volume_up: false` still deserialises (backward compatibility) but the app forces `true` on load and normalisation.

## Skydive operation helper (`smb-app.exe --skydive-helper` and the named pipe)

`Skydive.exe` runs at High integrity with `UIAccess`, so the normal-privilege `smb-app.exe` receives UIPI-blocked UI Automation (the status is yellow and the lower button is refused with `SkydivePermissionRequired`). To perform Skydive actions without elevating the whole app, only target control is split into a minimal helper mode: **the same `smb-app.exe` relaunched elevated with `--skydive-helper`** (no second file is needed). That mode is entered at the very top of `main.rs`, before the single-instance check, GUI, WebView2, HID and settings loading, and it only runs the named-pipe server loop:

```mermaid
sequenceDiagram
    participant U as User
    participant App as smb-app.exe (Medium, worker thread)
    participant Pipe as \\.\pipe\smb-skydive-helper-<random>
    participant H as smb-app.exe --skydive-helper (elevated, embedded helper)
    U->>App: Click "Skydive に接続…"
    App->>App: CreateNamedPipe (current-user-SID DACL, FIRST_PIPE_INSTANCE, REJECT_REMOTE_CLIENTS)
    App->>App: new_pipe_name() + new_token() (32 random bytes)
    App->>H: ShellExecuteExW(runas, SW_HIDE) --skydive-helper --pipe <name> --parent-pid <pid> --token <hex>
    U->>H: UAC prompt (first time only)
    H->>Pipe: connect; check server PID == --parent-pid and same user SID
    H->>App: {"token":"<hex>","pid":<helper pid>}
    App->>App: check client PID == launched helper PID, same user SID, token
    App->>H: {"ok":true}
    App->>H: {"verb":"snapshot"|"invoke"|"ping"|"shutdown","id":N}
    H->>H: re-check Skydive state immediately before invoke
    H->>App: {"id":N,"ok":bool,"snapshot"?:UiSnapshot,"error"?:UiError}
    Note over H: Parent process handle is watched; parent exit or pipe close ends the helper immediately
```

- **Single binary.** `HelperBackedSkydiveUi::enable_helper()` launches `std::env::current_exe()` itself with `smb_skydive::helper_backend::SELF_HELPER_FLAG` (`--skydive-helper`) followed by `--pipe "<name>" --parent-pid <pid> --token <token>`. `main.rs` parses exactly those three options (the same rules as `serve-pipe`; unknown, missing or duplicate options exit 2 without echoing arguments), creates `WindowsSkydiveUia::new()` and runs `smb_skydive_helper::serve_pipe::serve(...)`. The token and pipe name are never logged. Exit codes: 0 normal / 2 bad arguments / 4 identity or handshake rejected / 5 other failure.
- **Development / diagnostic path kept.** `HelperBackedSkydiveUi::enable_helper_at(path)` launches the optional stand-alone `smb-skydive-helper.exe serve-pipe ...`; both forms share the same `serve_pipe` implementation and the same command-line tail (`helper_command_line`). `smb-skydive-helper.exe` is not required next to `smb-app.exe`.
- **Security properties.** Pipe DACL limited to the current user SID (`D:P(A;;GA;;;<sid>)`), `FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_REJECT_REMOTE_CLIENTS`, one instance, 64 KiB buffers. One-time random token compared in constant shape. Server checks client PID == launched helper PID, same user SID, token, and helper PID in the hello line; client checks the pipe prefix, server PID == `--parent-pid`, and same user SID. Mismatch → immediate disconnect/exit (helper exit code 4).
- **Allow-listed verbs.** `Ping`, `Snapshot`, `Invoke(StartListening | StopListening | StopTask | StopComposer)`, `Shutdown`. An explicit smart single press can request `StopComposer` for the same composer Stop across a capture-state change. The helper checks the exact stop route again and makes one attempt. Line-delimited JSON, maximum line 8 MiB, request/response `id` must match. The token, pipe name and task-title text are withheld.
- **Lifetime.** The helper watches the parent process handle (`WaitForMultipleObjects`) and exits when the parent dies or the pipe breaks (no orphans). `smb-app.exe` sends `Shutdown` in `disable_helper()`, in `RuntimeCommand::Shutdown`, and in `Drop`.
- **Single-shot CLI kept.** `smb-skydive-helper.exe` still offers `snapshot`, `invoke mic`, `invoke stop`, `serve-pipe`, and `--self-check` without the embedded mode; real-device `invoke mic` (Idle → Listening) and `invoke stop` (Listening → Idle) were confirmed with exit 0. Its `--self-check` includes named-pipe round-trip checks against a fake `SkydiveUiBackend`.
- **Tests of the embedded mode.** `crates/smb-app/tests/embedded_helper.rs` spawns the real `smb-app.exe` binary with `--skydive-helper` as a non-elevated child, performs the handshake / `ping` / `shutdown` and checks exit 0 (and exit 4 for a wrong token or a foreign `--parent-pid`, exit 2 for bad arguments). No `invoke` is ever sent and the live Skydive window is never touched.
- **Hardware verification.** Live runs (2026-12-27 and 2026-12-29) confirmed listening start/stop on Standard RX `2CA3:4015` and Mobile RX `2CA3:4011`, and confirmed running-task pill stop (`stop_task`) and composer stop (`stop_composer`) on Mobile RX `2CA3:4011` through the embedded helper. Other DJI receiver PIDs and Standard RX on the updated descriptor parser remain unverified on hardware. See [compatibility](COMPATIBILITY.md).
- **Unsigned executable.** The helper runs from an unsigned executable. See [security](../SECURITY.md).
- **Status model additions (`smb-core`).** `NoActionReason::SkydivePermissionRequired` (`skydive_permission_required`, `SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA`), `Attention::AllowSkydiveControl`, and `StatusFacts` / `BridgeStatus` fields `skydive_permission_required: bool` and `skydive_mic_active: Option<bool>`.

## Adding a new capability or target

1. Add the capability to `CapabilityMatrix` with an explicit initial `SupportState::Unverified`.
2. Record real-device evidence before flipping it to `Verified`; keep mock tests separate from hardware verification.
3. For a new DUML command, it must first be added to `AllowedReadOnlyCommand` with a documented read-only proof. This is a safety-critical change and must include tests proving every non-listed command remains forbidden. Setting writes, clock sync, storage format, and firmware commands must stay unrepresentable.
4. For a new target, implement `ActionTarget` and add mock tests for every state, including `Unknown` no-op and `Unconfirmed` results.
