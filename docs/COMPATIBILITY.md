# Compatibility and Verification Matrix

This document separates several status labels so they are never confused:

| Label | Meaning |
| --- | --- |
| **実機確認済み / Verified on hardware** | Observed on a physical device with the evidence recorded in [Real-device evidence summary](#real-device-evidence-summary) |
| **実機未確認 / Unverified** | Implemented or designed, but **not** confirmed on real hardware. Not guaranteed to work. |
| **ハードウェア非出力 / Not emitted by hardware** | Observed on hardware that the signal/event does not appear (e.g. rapid double press over HID) |
| **モック自動テスト済み / Mock tests pass** | Covered by automated tests using mock UIA, mock adapters, mock input, and temp config paths. Proves logic, **not** real-device behaviour. |
| **対象外 / Out of scope** | Deliberately not implemented (e.g. upper-button AI actions) |

Anything marked Unverified must not be relied on in production use. The automated test suite validates logic and fail-closed behaviour only.

Hardware checks in December 2026 used Windows 11 x64, release builds compiled with Rust 1.100 (2021 edition), and the DJI Mic Mini 2S Standard RX (`2CA3:4015`) or Mobile RX (`2CA3:4011`). The v1.0.0 button tests on 2026-12-29 used the Mobile RX.

**v1.1.0 (2026-12-29).** [Windows CI](https://github.com/desktop-jun/skydive-mic-bridge/actions/runs/52529213563) passed 530 Rust tests, exercised the Japanese and English dashboard, settings and diagnostics with mock IPC, and ran the single-file self-check. These tests used no physical DJI receiver. All receiver observations below predate v1.1.0.

## Real-device verification matrix (RX and features)

| Target / feature | Implementation and mock tests | Real-device status | Notes |
| --- | --- | --- | --- |
| Standard RX `2CA3:4015` — HID COL01 lower link-button single press (`06 01` → `06 00`) | Implemented (`smb-dji::live`); decoder unit tests; acceptance tests | **実機確認済み / Verified on hardware** | Report ID `0x06`, payload `0x01` rising edge; 1–3 ms later `06 00` with `Consumer: Volume Increment (0x000C:0x00E9)`. COL01 is RX-level (2 bytes, no TX ID). |
| Standard RX `2CA3:4015` — rapid double press | Recogniser + capability remain in the engine; setting removed from the UI; mock tests | **ハードウェア非出力 / Not emitted by hardware** | Rapid double press produced no HID output / no reaction. `lower_double_press` stays `Unverified` by default. |
| Standard RX `2CA3:4015` — long press / upper button | Upper button and `LongPress` never fire AI actions | **対象外 / Out of scope** (by design) | Upper button is never mapped. |
| Standard RX `2CA3:4015` — single-unit operation + coexistence with a normal mic | Manual RX binding fail-closed logic; mock tests | **実機確認済み（1 台運用・通常モード）/ Verified (single unit, Normal mode)** | With the TX in Normal mode the microphone continues to work as before. |
| Standard RX `2CA3:4015` — TX serial / battery / audio routing via Bulk | Decoders and `BridgeEngine` integration; mock tests | **実機未確認 / Unverified** | Requires WinUSB bound to MI_04. Real hardware had MI_04 unbound (Code 28). |
| Other DJI USB receivers, including `2CA3:4115` | Descriptor-based HID support and press-to-consent tests | **HID 互換・実機未検証 / HID-compatible when the descriptor matches** | Requires HID Consumer Control with input usage `0x00E9`. Connect one receiver, then grant permission with its physical button. This does not establish model-specific Bulk or TX support. |
| Mobile RX `2CA3:4011` — HID COL01 lower link-button single-press detection | HID COL01 (`0x000C:0x0001`, 3-byte input report) | **実機確認済み / Verified on hardware** | On 2026-12-29, `smb-diag probe` found `VID_2CA3&PID_4011` `MI_00 COL01` (`input=3`, `open read-only: OK`) and the app received a short press. |
| Mobile RX `2CA3:4011` — Skydive voice input start and stop | Runtime tests and live embedded helper | **実機確認済み（開始・停止）/ Verified on hardware (start, stop)** | On 2026-12-29, pressing the lower button started voice input and pressing it again stopped listening. This was verified with the pre-release embedded helper and with the v1.0.0 HID parser. |
| Mobile RX `2CA3:4011` — MI_06 Bulk v1 heartbeat | v1 heartbeat parser, MI_06 discovery; mock tests | **実機未確認 / Unverified** | Bulk path was not tested on hardware in this release. |
| Two TXs connected at once (per-TX attribution, serial swap, duplicate serial) | `BridgeEngine` attribution + acceptance tests | **実機未確認 / Unverified** | Mock tests cover Verified attribution, duplicate-serial ambiguous, slot swap, reversed order, reconnect. |
| WinUSB bound MI_04 — real Bulk traffic | Passive Bulk reader + allow-listed Get version; mock tests | **実機未確認 / Unverified** | Not bound and not tested on hardware; the app never binds drivers automatically. |
| Skydive.exe launched — real UIA state detection and start/stop listening | `WindowsSkydiveUia` (batched read), `SkydiveController`; `smb-skydive` tests (mock UIA / mock shortcut, one real-window batched read) | **実機確認済み（開始・停止）/ Verified on hardware (start, stop)** | Project hardware check (2026-12-27), through the app and the elevated helper: Idle → Listening → Idle driven by the lower button. That run covered listening only. See the 2026-12-29 Mobile RX task-stop results below. |
| Skydive launch shortcut via `SendInput` | `ShortcutSpec`, `ShortcutSender`, key recorder UI; mock tests | **送信は実機未確認 / Sending unverified** | Default `Ctrl+Shift+Space`, confirmed from the Windows Skydive tooltip reported by the user; actually sending it from this app has not been exercised. A cleared shortcut (`null`) sends nothing. A saved config that already has `null` keeps it. |
| Skydive work pill without a `Title` element | Recorded UIA structure, classifier and Invoke planner tests | **構造を実機確認済み / Layout observed on hardware** | A read-only elevated snapshot on 2026-12-29 showed one usable `Stop` named “Stop Skydive”, one `Expand`, and a redacted name on a visible XAML element without a known AutomationId. Capture was active. The listening snapshot had a `Title` named “Listening” and no redacted text in the pill. |
| Smart single press (TaskRunning → stop task) | UIA, controller and runtime tests + live embedded helper | **実機確認済み（作業ピル・コンポーザー）/ Verified on hardware (work pill and composer)** | On 2026-12-29 with Mobile RX `2CA3:4011` and v1.0.0 builds, pressing the lower button stopped a running Skydive work pill (`stop_task`, Confirmed `[Live]`) and stopped the work-start composer `■` (`stop_composer`). |
| Work-start composer and task pill transition | Classifier, Invoke planner and controller tests + live embedded helper | **実機確認済み / Verified on hardware** | On 2026-12-29 an elevated snapshot showed one ready Mic and one ready Stop in the composer, and live pressing stopped the composer `■` through `stop_composer`. Tests cover Stop taking precedence over Mic, keeping task state when the pill indicates work before its Stop appears, and avoiding cross-state retargeting. |
| Minimal elevated helper `smb-skydive-helper.exe` — single-shot `invoke mic` (Idle → Listening) | `smb-skydive-helper` single-shot CLI + `WindowsSkydiveUia` preconditions; unit/self-check tests | **実機確認済み / Verified on hardware** | Confirmed on the real `Skydive.exe` with exit 0 (2026-12 project hardware check): state confirmed Idle → Listening. |
| Minimal elevated helper `smb-skydive-helper.exe` — single-shot `invoke stop` (Listening → Idle) | Same | **実機確認済み / Verified on hardware** | Confirmed on the real `Skydive.exe` with exit 0 (2026-12 project hardware check): state confirmed Listening → Idle. |
| Minimal elevated helper `smb-skydive-helper.exe` — read-only `snapshot` and `--self-check` | `snapshot --json`, 56 self-check items including 6 named-pipe checks against a fake backend | **実機確認済み（非昇格・読み取り専用）/ Verified read-only** | Non-elevated `snapshot` exits 0 and reports `uipi_blocked=true` honestly; `--self-check` reports 56 passed / 0 failed. |
| `smb-app.exe` → UAC (`runas`) → `smb-skydive-helper.exe serve-pipe` → named pipe → real Skydive invoke | `HelperBackedSkydiveUi`, `helper_ipc` pipe server/client, `serve_pipe`; real named-pipe round-trip tests with a fake `SkydiveUiBackend`, non-elevated child helper lifecycle tests, `smb-app` runtime tests | **実機確認済み / Verified on hardware** | Project hardware check (2026-12-27): the app button → UAC → helper connected over the pipe, and lower-button presses produced `ListeningStarted` / `ListeningStopped` on the real `Skydive.exe`. Made with the build before the single-switch / 6 s start wait / late-confirmation changes; not repeated with the final build. That check used the stand-alone `smb-skydive-helper.exe serve-pipe` form (the single-binary change came later). |
| Embedded helper mode `smb-app.exe --skydive-helper` (single-binary distribution): token handshake, `ping`, `shutdown`, exit codes | `crates/smb-app/tests/embedded_helper.rs` spawns the real `smb-app.exe` as a non-elevated child against a real `HelperPipeServer`; `helper_backend` unit test for the command line | **実機確認済み（UAC 昇格・接続済み・待機中表示）/ Verified on hardware (UAC elevation, connected, standby shown)** | Project hardware check (2026-12-29) with the 0.2.0 single binary: the app itself relaunched `smb-app.exe --skydive-helper` through UAC, the helper connected over the pipe, and Skydive showed as 「待機中」 (idle, connected). The end-to-end `invoke` on that build was not reached because the mobile RX press was refused (fixed in 0.2.1). Automated checks: `Ping` → `Pong`, `Shutdown` → `ShuttingDown`, then the child exits 0; closing the pipe also makes it exit 0; a wrong token or a foreign `--parent-pid` exits 4; bad / missing / duplicate arguments exit 2. |
| Load while the helper is connected | Edge-driven UI reads (`LightSignal`, `ObserveSchedule`), batched reads, Per-Monitor-V2 DPI scope; unit tests and read-only measurements | **実機確認済み / Verified on hardware** | Same check, after the fix: helper CPU time 0.17 s, no PC-wide lag. Before the fix the whole PC became extremely slow while the helper was connected. |
| Start confirmed within 6 s; a start seen after the wait is still confirmed and owned by the Listen-Guard | `SettlePolicy::listening_start`, `BridgeEngine::note_listening_observed`, `EngineEvent::ListeningStartConfirmedLate`; unit and acceptance tests | **実機未確認 / Unverified** | Motivated by the hardware log (Skydive needed 2.5–4 s to show "Listening"; 4 of 5 starts were reported unconfirmed under the old 2.5 s wait). The change itself has tests only. |
| Stopping a voice session shown without the recorded pill layout (composer `Mic` named "Stop Voice" / "Cancel voice connection", composer `Stop`, pill in another voice status) | `evaluate_snapshot` rules 5–6, `StateDetail::stop_via`, `plan_invoke`; unit tests including the fail-closed cases | **実機未確認 / Unverified** | Added after the hardware log showed a press being refused as `Unknown` while Skydive was listening with the composer open. The real name of the `Mic` button in that state was not logged; if it is neither of the two names the state stays `Unknown` and the card says so. |
| One switch only ("下ボタンで Skydive を操作"); no separate pause | Master switch forced on in `RuntimeWorker::new`; header switch, tray item and UI action removed; runtime tests | **実機未確認 / Unverified** | An old config with `master_enabled: false` no longer leaves the app paused. With no consented receiver a press still does nothing. |
| DJI Volume-Up suppression — real key press | 9 unit tests (`volume_suppression.rs`) | **実機確認済み / Verified on hardware** | Project hardware check (2026-12-27): suppressed 9 times in the run above. Suppression is now automatic with no setting: the hook is installed only while 「下ボタンで Skydive を操作」 is ON and a press would actually be acted on (consented receiver connected); that linkage has tests only. |
| DJI Volume-Up suppression — Win32 hook install/uninstall | GUI smoke (previous UI) + runtime tests | **実機確認済み（設置・OFF・解除・終了・旧 UI）/ Verified lifecycle (previous UI)** | Observed with the previous UI when toggled by the opt-in switch. The automatic install/uninstall policy (no setting; follows Skydive operation) has tests only. |
| Autostart registry (`HKCU\...\Run`) | Mock autostart backend tests; initial OFF; `--self-check` snapshot | **実機未確認（ON/OFF 書込）/ Unverified for actual write** | Real hardware confirmed that `--self-check` leaves `HKCU\...\Run` unchanged. |
| `--self-check` read-only smoke | Mock worker, temp config path | **実機確認済み / Verified on hardware** | Exit code 0; `HKCU\...\Run`, DJI PnP state, and audio configuration unchanged before/after. |
| Live GUI start (HID COL01 attach, WinUSB-unbound display, safe exit) | `spawn_gui_worker_live` | **実機確認済み / Verified on hardware** | Confirmed via GUI smoke log. |
| `2CA3:4015` HID COL03 — mic in/out of charging case | Not used | **ハードウェア非出力 / Not emitted** | Project hardware check (2026-12): 0 events. The app does not claim to see case state over HID. |
| Receiver consent (press-to-consent), dashboard status | Implemented; unit and mock tests | **実機確認済み（許可・緑・青）/ Verified on hardware (consent, green, blue)** | Used in the 2026-12-27 check to reach the working state; the blue "listening" card was seen. Consent is per receiver and covers every mic linked to it. |
| Tray colours and blink, balloons, listening time limit (default 10 min), WebView2 release in tray | Implemented; unit and mock tests | **実機未確認 / Unverified** | Not specifically observed. |

## Acceptance tests (specification chapter 7)

All 49 integration tests in `crates/smb-dji/tests/acceptance.rs` pass with mock adapters and a fake target. They validate logic and fail-closed behaviour; they are **not** hardware evidence.

| # | Scenario | Test function(s) | Result |
| --- | --- | --- | --- |
| 1 | Defaults are fail-closed | `defaults_are_fail_closed` | Pass (mock) |
| 2 | TX A alone in Skydive: first press toggles, next press (double) stops | `tx_a_alone_in_skydive_fires_toggle_and_second_press_stops` | Pass (mock) |
| 3 | TX B alone in Normal mode never fires | `tx_b_alone_in_normal_mode_never_fires` | Pass (mock) |
| 4 | TX A + TX B: verified per-TX attribution acts only for Skydive TX; duplicate serial is ambiguous | `tx_a_and_tx_b_simultaneous_use_verified_per_tx_attribution`, `duplicate_serial_is_ambiguous_and_never_fires` | Pass (mock) |
| 5 | Mode profiles follow TX identity across slot swap and connection-order reversal / reconnect | `mode_profiles_follow_tx_identity_across_slot_swap`, `reversed_connection_order_and_reconnect_keep_serial_identity` | Pass (mock) |
| 6 | Standard RX ↔ mobile RX: same serial inherits identity; missing serial locks (ambiguous) | `standard_and_mobile_receiver_inherit_serial_identity_but_lock_when_serial_missing` | Pass (mock) |
| 7 | Manual registration is explicit and stales on topology change | `manual_registration_is_explicit_and_stales_on_topology_change` | Pass (mock) |
| 8 | Upper buttons and lower long press never fire AI actions | `upper_buttons_and_lower_long_press_never_fire_ai_actions` | Pass (mock) |
| 9 | Double press waits for the window and stops the task only; unsupported double press uses short press; deadline boundary | `double_press_waits_for_window_and_stops_task_only`, `unsupported_double_press_uses_short_press_only`, `second_press_exactly_at_window_deadline_counts_as_double` | Pass (mock) |
| 10 | RX unplug cancels pending double tap; TX disconnect cancels pending and stops app-owned session | `receiver_unplug_cancels_pending_double_tap_and_never_acts_while_disconnected`, `tx_disconnect_cancels_pending_and_stops_app_owned_session` | Pass (mock) |
| 11 | Sleep resume cancels gestures, stops owned session, clears topology; Unknown state is untouched | `sleep_resume_cancels_gestures_stops_owned_session_and_clears_topology`, `sleep_resume_does_not_operate_when_state_is_unknown` | Pass (mock) |
| 12 | Other USB devices and unknown protocol frames do not react | `other_usb_devices_and_unknown_protocol_frames_do_not_react` | Pass (mock) |
| 13 | Skydive manual open/close sync and Unknown state no-op | `skydive_manual_open_close_sync_and_unknown_state_noop` | Pass (mock) |
| 14 | ListenGuard attempts stop on disconnect and warns when unconfirmed | `listen_guard_attempts_stop_on_disconnect_and_warns_if_unconfirmed` | Pass (mock) |
| 15 | Disabling the engine's master switch stops the owned session and cancels pending gestures (the app keeps it on and offers the control switch only) | `disabling_master_switch_stops_owned_session_and_cancels_pending` | Pass (mock) |
| 16 | Only the allow-listed Get version frame can be sent | `only_allowlisted_get_version_frame_can_be_sent` | Pass (mock) |
| 17 | Passive DUML stream yields routing/model without enabling buttons | `passive_duml_stream_yields_routing_and_receiver_model_without_enabling_buttons` | Pass (mock) |
| 18 | TX snapshot replaces stale slots; reconnect resets state | `transmitter_snapshot_replaces_stale_slots_and_reconnect_resets_state` | Pass (mock) |
| 19 | RX-level HID event fail-closed rules: no observation/RX binding → ambiguous; single verified TX → fires; two TX → ambiguous; short serial → ambiguous; RX manual binding allowed and revoked fail-closed | `rx_level_hid_event_fails_closed_without_observation_or_rx_binding`, `rx_level_hid_event_fires_only_with_single_verified_tx`, `rx_level_hid_event_with_two_tx_is_ambiguous_and_never_fires`, `rx_level_hid_event_with_unverified_short_serial_is_ambiguous`, `rx_manual_binding_allows_rx_level_hid_short_press_and_revokes_fail_closed`, `rx_manual_binding_revoked_on_reconnect_unplug_resume_and_observation` | Pass (mock) |
| 20 | Double-press capability follows real-device confirmation | `double_press_capability_follows_real_device_confirmation` | Pass (mock) |
| 21 | Smart single press ON stops a running task; OFF ignores it; Unconfirmed stop is reported | `smart_single_press_on_stops_running_task_and_keeps_other_states`, `smart_single_press_off_ignores_task_running_and_unknown`, `smart_single_press_task_stop_unconfirmed_is_reported` | Pass (mock) |
| 22 | Volume suppression is effective only for a single verified Skydive TX | `volume_suppression_effective_requires_single_verified_skydive_tx` | Pass (mock) |

## Real-device evidence summary

**Mobile RX `2CA3:4011` (2026-12-29, v1.0.0).** Lower-button presses reached the app through the Windows HID parser (`HidP_GetUsages`, `0x00E9`). They started and stopped voice input, stopped a running task through the work pill (`stop_task`), and stopped work through the composer (`stop_composer`).

**Standard RX `2CA3:4015` (December 2026, single TX, Windows 11 x64, earlier builds).** Raw evidence files were collected locally during the initial development and verification runs and are summarised here; they are not shipped in the repository.

| Observation | Evidence |
| --- | --- |
| USB identity | Standard RX `VID_2CA3`, `PID_4015`. Composite children: MI_00 HID, MI_01 USB Audio, MI_04 `com.dji.mic` (function driver not installed, Problem Code 28). |
| Audio endpoint (read-only) | Windows capture endpoint "DJI Wireless Mic Rx", 2 channels, 48 kHz, 24-bit. Read-only inspection only; no audio setting was changed. |
| HID collections | COL01 Consumer/Volume (`UsagePage 0x000C`, `Usage 0x0001`), plus telephony/other vendor collections. Only COL01 `ReportID 0x06` carried button presses. |
| Lower link-button single press | `06 01` on COL01, then 1–3 ms later `06 00`; decoded as `Consumer: Volume Increment (0x000C:0x00E9)`. Repeated single presses produced the same pattern. |
| Rapid double press | No HID report was produced by the hardware for a quick double press; the double-press recogniser therefore stays unverified/unused by default. |
| No TX identifier in HID | The COL01 report is a fixed 2-byte RX-level report and contains no slot or serial information. |
| Zero-driver operation | All of the above was observed with no driver changes; MI_04 remained unbound. |
| `smb-diag watch-bulk` with MI_04 unbound | Shows the structured unbound guide and exits without changing drivers. |
| `smb-app.exe --self-check` | Exit code 0. Before/after snapshots of `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, DJI PnP devices, and audio endpoints were identical. |
| GUI smoke (live) | Live start shows the RX connected and HID COL01 attached; with WinUSB unbound the audio path is shown as unverified separation. Enabling suppression (previous UI: opt-in toggle; now automatic while Skydive operation is possible) installs the hook (logged), disabling it unhooks, and "安全終了" exits with code 0. |
| Skydive.exe background standby windows (read-only probe) | Only `OpenAI.Skydive.Taskbar.<GUID>` (title "Skydive") was visible; its UIA tree was a `Window` (offscreen) and a `TitleBar`, at (-32000, -32000). The `WinUIDesktopWin32WindowClass` windows and `OpenAI.Skydive.Overlay` were hidden. |
| Standby classification (read-only snapshot) | With Skydive in standby, the backend snapshot classified as `NotRunning` (0 windows inspected, 1 auxiliary skipped, no errors). No shortcut was sent and no element was invoked. |
| Volume-Up suppression of a real key press | Reported successful in the project hardware check (2026-12, single press with green light). |
| Single-shot helper `invoke mic` / `invoke stop` against real Skydive.exe | Project hardware check (2026-12): both commands exited 0 and the states were confirmed Idle → Listening and Listening → Idle. |
| App → UAC → separate helper (named pipe) → real Skydive.exe | Project hardware check (2026-12-27): lower-button presses logged `ListeningStarted` and `ListeningStopped`. Volume-Up suppression counted 9, and helper CPU time was 0.17 s with no PC-wide lag after the performance fix. |
| Time from Invoke to "Listening" | Same log: 2.5–4 s ("Starting voice…" first). With the 2.5 s wait of that build 4 of 5 starts were reported unconfirmed and then turned blue. |

Changes reflected after these observations (covered by unit tests or a local GUI smoke run, not hardware evidence for button or Skydive operation):

- A visible taskbar helper or minimized Skydive window is not treated as the Skydive UI. An on-screen window without a known marker remains `Unknown` (no operation). A minimized main window is also classified `NotRunning`; this has not been observed on the real app.
- WebView2 light UI replacing the native controls: checked at 100% scaling only (default and minimum size) with a temporary profile — tab switching, manual registration, mode switch, inline rename field, log copy, second-instance exit 0, hide on close, safe exit 0 with no WebView2 process left. Press pulse, sleep resume, replug, 125/150% scaling and the tray menu were not exercised on this UI. The GUI smoke row above (suppression hook install/unhook) was observed with the previous UI.
- The HID reader keeps one overlapped read pending until a report or shutdown. v1.0.0 uses the descriptor length and parses Volume Increment with the Windows HID API. Earlier builds detected `06 01` / `06 00` on the Mic Mini 2S Standard and Mobile receivers. A physical button test with this parser is still pending for the Standard RX.
- Single-instance guard and related P0/P1 fixes (receiver resync after resume/replug, suppression ordering).

## Not verified in this release (summary)

- Mobile RX `2CA3:4011` Bulk (`MI_06` v1 heartbeat), `2CA3:4115`, and DJI Mic 3 hardware behaviour (Mobile RX `2CA3:4011` HID COL01 lower-button single press is verified on hardware, 2026-12-29).
- Real Bulk traffic after WinUSB binding to MI_04/MI_06 (serial, battery, audio routing, model `DM203_RX`/`DM303_RX`).
- Voice input and task stopping through the v1.0.0 HID parser on Standard RX `2CA3:4015` and other DJI receivers beyond the verified Mobile RX `2CA3:4011`.
- Sending the `SendInput` launch shortcut, late start confirmation, the alternate composer stop layouts and the automatic volume hook policy.
- Two simultaneous TXs on hardware.
- The six tray colours, blue blink, balloons, the tray menu item for the control switch and WebView2 destroy/recreate (memory saving not measured).
- The redesigned dashboard (macOS-style light single screen, toolbar segmented control, "?" popovers, 520×520 default window, light title bar) inside the real app window. It was checked only as headless Edge screenshots of the same HTML/CSS/JS with mock data at 520×520, 460×460 and 760×560, where Home and Settings do not scroll; the real window size, WebView2 rendering, 125/150% scaling, hovering with a real pointer and keyboard use were not exercised.
- Real registry writes for autostart ON/OFF.
- Audio routing separation (stereo / Safety Track) on hardware.
- Windows 10 and non-x64 platforms.
