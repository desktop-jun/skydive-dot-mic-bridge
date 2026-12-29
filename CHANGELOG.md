# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.2.1] - 2026-12-29

### Fixed

- The mobile receiver (`2CA3:4011`) is now eligible for Skydive control by a lower-button single press after user consent. In 0.2.0 the app received the press but rejected it as unverified.
- The app rechecks short-press support when receivers connect or disconnect. Switching to an unverified receiver such as `2CA3:4115` blocks short-press actions.

Hardware testing for the 0.2.0 embedded helper reached UAC elevation, connection and idle status. The 0.2.1 fix has automated start and stop coverage with a simulated Skydive UI. See [compatibility and hardware verification](docs/COMPATIBILITY.md).

## [0.2.0] - 2026-12-29

### Added

- **Mobile RX (`2CA3:4011`) HID COL01 verified on real hardware (2026-12-29).** Read-only `smb-diag probe` confirmed `VID_2CA3&PID_4011` `MI_00 COL01` (`UsagePage 0x000C / Usage 0x0001`, 3-byte input report) and zero-driver lower-button operation was confirmed on real hardware (`MI_06` Bulk remains unverified).
- **Minimal elevated helper `smb-skydive-helper` and its named-pipe link.** Because `Skydive.exe` runs at High integrity, the dashboard is not elevated itself: when the user presses "Skydive に接続…", `smb-app.exe` starts an elevated minimal helper only (originally the separate `smb-skydive-helper.exe`; now `smb-app.exe --skydive-helper`, see Changed below; workspace crate `smb-skydive-helper`, MIT). The two processes talk over `\\.\pipe\smb-skydive-helper-<random>` (DACL for the current-user SID only, `FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_REJECT_REMOTE_CLIENTS`, one-time 32-byte token, parent-PID and same-user checks). The helper accepts only Ping / Snapshot / Invoke (`StartListening` | `StopListening` | `StopTask`) / Shutdown, re-reads Skydive's state before each action, never receives window titles, and exits when the parent or the pipe goes away. Without the helper, `smb-app.exe` only displays read-only state.
- **Dashboard final polish (macOS-style light look).** "聞き取りの自動停止" is now a popup menu ("5分後 / 10分後 / 30分後 / オフ / 時間を指定…", with the current custom value listed as well); a preset saves immediately, and "時間を指定…" swaps the same spot for a minutes field with 保存 / キャンセル. Several labels were reworded ("待機中", "状態を確認できません", "最後に押したとき", "1回押しで起動と開始"), the settings heading 「安全と音量」 became 「安全」 (listening auto-stop only) and the one-line footnote at the bottom of the settings tab explains the automatic Volume-Up suppression, the permission link became a neutral "許可を取り消す" button, the primary blue button uses `#006ADC` (hover `#005BBF`, active `#004FA8`) for WCAG AA contrast, every control shows the same 2 px `#007AFF` focus ring, and pressed controls darken slightly for about 80 ms. Every line of the "?" explanation popovers now ends with "。".

### Changed

- **Single-binary distribution: `smb-app.exe` is one self-contained file.** Pressing "Skydive に接続…" now relaunches the same `smb-app.exe` elevated as `smb-app.exe --skydive-helper --pipe <name> --parent-pid <pid> --token <token>` via `ShellExecuteExW("runas", SW_HIDE)` instead of looking for `smb-skydive-helper.exe` next to itself (no "place the helper next to the app" step any more). The flag is handled at the very top of `main.rs`, before the single-instance check, GUI, WebView2, HID and settings loading; unknown, missing or duplicate arguments exit 2, a failed peer check exits 4, and the token and pipe name are never printed. The helper implementation stays in the `smb-skydive-helper` crate and is compiled into `smb-app.exe`; no third-party dependency was added. `smb-skydive-helper.exe` remains available as an optional single-shot CLI (`snapshot` / `invoke` / `serve-pipe` / `--self-check`) for development and diagnostics, and `enable_helper_at` still launches it. New integration tests in `crates/smb-app/tests/embedded_helper.rs` run the real `smb-app.exe --skydive-helper` as a non-elevated child against a real pipe server (handshake, Ping → Pong, Shutdown → exit 0, closed pipe → exit 0, wrong token or foreign parent PID → exit 4, bad arguments → exit 2). The embedded path has not yet been exercised through UAC on hardware.
- **Dashboard redesigned as a quiet single screen in the manner of the macOS System Settings.** It uses the standard light appearance: a `#F5F5F7` window, white grouped boxes with a hairline border, `#1D1D1F` text and `#007AFF` for switches and accents, and the window asks Windows for a light title bar. Colour is otherwise used only for 8 px status dots and the tint of the status icon, with no glow, gradients or coloured pills. A 46 px toolbar holds a centred segmented control (ホーム / 設定 / 診断) and the receiver status as small text. Every row is one line: label, a small "?" button, and the value or control. Explanations are no longer printed in the rows; they appear in a popover when the "?" is hovered or focused (kept inside the window, also for dynamic details such as the helper's PID, the reason a state cannot be read, and the capability list). The default window is 520×520 (minimum 460×460) and the Home and Settings tabs fit it without scrolling; in Diagnostics only the log box scrolls. Switches are 38×22 and blue, buttons 26 px high. Japanese text still breaks at phrase boundaries where the WebView supports it, and full-width parentheses are drawn with a fixed-width glyph (BIZ UDGothic or Meiryo, if installed) so they no longer look half-width; a few labels were re-spaced ("WinUSB パッシブ Bulk", "受信機（RX）", "…ABCD（14文字）"). Home is arranged around Skydive: the status card (what is going on, what a press does now, and the one button to press when something is needed), then a Skydive group (接続 / 状態 / マイクの使用), then the mic-button group (the switch and the permission). The helper is no longer shown as "操作ヘルパー / 有効にする": the row is "接続" with "未接続 / 接続済み" and the button is "Skydive に接続…". At most one blue button is shown: when the status card offers the action, the row does not repeat it; when Skydive can be operated without the helper the row says "接続済み" and offers no button. The status sentences were reworded to match ("Skydive に接続していません"), and the state texts "未起動 / 待機中" and "タスク実行中" became "画面に出ていません" and "作業中". Actions and behaviour are unchanged. Checked with headless Edge at the real 520×520 viewport (including an open popover) and at 460×460 and 760×560; not launched as the real app window, so the light title bar itself has not been seen.
- Dashboard rebuilt around one six-colour status and "what happens if I press now"; press-to-consent with countdown; a "control Skydive with the lower button" ON/OFF switch replaces Normal/Skydive wording; feedback for presses that did nothing.
- Tray icon follows the six states (blue blinks while listening; balloon on an unconfirmed stop, dismissible from the menu or window).
- Listening time limit setting (default 10 minutes).
- WebView2 is destroyed while the window is hidden in the tray and recreated on reopen.
- Removed from the UI: double-press settings, TX2 card without an observed second mic; Dry-Run moved to diagnostics.

- The launch shortcut now defaults to `Ctrl+Shift+Space` (a saved `null` stays unset) and is recorded by pressing the keys in the settings tab.

The new window and tray have not been launched on hardware.

- **One switch only.** The "pause" (master) switch in the header and the tray menu is gone. It did the same thing as "下ボタンで Skydive を操作" a second time, and after start-up it could leave the app "paused" for no visible reason. The engine's master switch is now always on in the app (an old config with `master_enabled: false` is accepted and ignored); "下ボタンで Skydive を操作" ON/OFF is the only control, also in the tray menu. Nothing changes for a receiver without consent: its button still does nothing. Switching the control OFF still attempts to stop a session the app started.
- **DJI Volume-Up suppression is now automatic, with no setting.** While the app can operate Skydive (consented receiver connected and 「下ボタンで Skydive を操作」 ON), the `WH_KEYBOARD_LL` hook is installed automatically and suppresses the DJI lower-button Volume-Up pulse (`06 01`, a single 120 ms pulse, fail-open). Other keyboards' Volume-Up keys are untouched. The 「下ボタンの音量アップを防ぐ」 toggle row and its ON confirmation dialog were removed from the settings tab; the settings heading 「安全と音量」 became 「安全」 (listening auto-stop only), and the footnote at the bottom of the settings tab says 「下ボタンで Skydive を操作できる間は、DJI 下ボタンの音量アップを自動で防ぎます。」. `suppress_dji_volume_up` now defaults to `true`; an older `config.json` containing `false` still deserialises, but the app forces `true` on load and normalisation. The hook is still removed automatically on control OFF, when consent is missing, on receiver disconnect and on exit.
- Starting to listen is confirmed for up to 6 s (200 ms steps) instead of 2.5 s; stopping keeps 2.5 s. On real hardware Skydive needed 2.5–4 s to go from "Starting voice…" to "Listening".
- A start that is seen only after that wait (within 15 s of the press) is still confirmed: the stale "could not be confirmed" feedback is replaced and the session is owned by the Listen-Guard, so the time limit and the stop at exit cover it. While the Skydive UI is readable but in a state that cannot be classified, it is re-read once a second for at most 20 s.

- **A voice session that is on can always be stopped with the button.** In the hardware log a start left the composer open with a `Mic` button that no longer had its idle name and no task pill; that was classified `Unknown`, so the press meant to stop it did nothing. Now, wherever one unambiguous, usable stop element is shown together with a sign of a voice session, the state is `Listening` and a press invokes exactly that element: the pill's `Stop` for any voice-status title (with the microphone open, or for "Listening" / "Starting voice…" / "Voice paused" / "Microphone muted"), a `Stop` in the composer while the microphone is open, or the composer's `Mic` while it is named "Stop Voice" or "Cancel voice connection" and the microphone is open. Every such case is flagged as a rule not yet recorded on a real machine, the result is still confirmed by reading the UI afterwards, and what counts as idle (what allows a start) is unchanged. Nothing else is pressed: an unknown `Mic` name, "Voice unavailable", two candidates, an incomplete read or the integrity barrier remain `Unknown`.
- When the state is `Unknown`, the Skydive card says why and what to do (administrator rights → enable the helper; microphone in use but no stop button identified → stop it in Skydive; otherwise a screen in transition or an unknown one).
- The status no longer flashes orange ("状態を読めません") for a moment while Skydive animates from idle to listening. When a settled state is followed by an unreadable one that is not a permission block, the dashboard keeps showing the settled state for up to 2.5 s (`TRANSITION_GRACE_MS`) and only then turns orange. This is display only: a press is still judged on a fresh read and does nothing while the screen cannot be read. A permission block (UIPI) and an unreadable screen at start-up are shown at once, as before.

Hardware check (2026-12-27, with the separate helper): lower-button presses started and stopped listening in the real `Skydive.exe`, Volume-Up suppression worked 9 times, and the helper used 0.17 s of CPU time with no PC-wide lag after the performance fix. The start and stop handling changes above have unit test coverage. The log did not capture the composer's `Mic` button name, so the handling of "Stop Voice" and "Cancel voice connection" still needs hardware verification.

### Fixed

- **The whole PC became extremely slow while the Skydive helper was connected.** Three causes, all removed:
  - The Skydive UI was read once per second, through the helper, element by element. It is now read only when a cheap local signal (process list, window list, capture session) changes, on a button press, and right after the helper connects; an idle app reads it zero times.
  - `smb-skydive-helper.exe` is not DPI aware, and in such a process every UI Automation step from a top-level window to its children waited about 4 s inside the window manager on the development machine, slowing the windows of every other process about 40× meanwhile. All UI Automation work now runs Per-Monitor-V2 DPI aware on its thread (also in `smb-diag probe-skydive`).
  - One read is now two cross-process calls per window (`FindAllBuildCache` with a cache request) instead of about ten per element; behind the integrity barrier UI Automation is skipped.
- The confirming wait after an operation ends after 2.5 s of real time; it used to be 25 re-reads however long each took.
- With a receiver connected and its Bulk interface not bound to WinUSB (the ordinary setup), every device of the machine was enumerated every 1.5 s. The lookup now runs once and again only on a device change, and lists USB devices only. The HID lookup no longer reopens known collections every second.
- The worker no longer rebuilds and publishes the dashboard snapshot five times a second when nothing changed.
- A failing volume-suppression hook is retried with a growing pause (5 s … 5 min) instead of every 200 ms.

Measured on the development machine, read-only:

- One UI Automation read of the same test window on the same thread: 4.06 s when the thread is not DPI aware, 3.5 ms when it is.
- While a thread sat in that 4 s wait, a `WM_NULL` round trip plus `GetWindowRect` to the taskbar from another process took 156 ms (median) instead of 3.8 ms.
- `smb-skydive-helper.exe snapshot`, not elevated: 4.4 s before (one Skydive window was on screen), 0.08 s after (Skydive showed no recognised window at that moment, so these two runs are not like for like).
- `smb-diag probe-skydive`, which still walks every Skydive window element by element: 0.09 s after.

The elevated helper path (`serve-pipe`) and a real Invoke were not exercised while these fixes were written; the project hardware check of 2026-12-27 (above) then confirmed them.

After binding WinUSB to MI_04 while the app is running, replug the receiver or restart the app.

## 0.1.0 - 2026-12-22

First public release. **Real-device verification is partial — see [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).**

### Added

- **Workspace** — `smb-core`, `smb-dji`, `smb-skydive`, `smb-app`, `smb-diag` (Rust 2021, MIT).
- **Safety allowlist (`smb-core::safety`)** — `AllowedReadOnlyCommand` (`PassiveListenOnly`, `DumlV2GetVersion` only), typed `AllowlistedCommandFrame`, fail-closed `is_forbidden_command_id`, documented forbidden list (`0x0033`, `0x0007`, `0x5B/0x01`, …).
- **Fail-closed TX attribution** — 14-character hardware serial identity, RX-level manual binding (single RX, zero TX observations, user-confirmed) with automatic revocation on reconnect/second RX/disconnect/topology change/sleep resume/exit.
- **Mode and capability model** — `TxMode::{Normal, Skydive}` (Normal default), `ModeGate`, `CapabilityMatrix` with `Verified`/`Unverified`/`Unsupported`, honest audio-routing status separate from button mode.
- **Gesture recognition** — configurable 350 ms window (150–800 ms), Upper button/long press never fire AI actions, double press is opt-in until confirmed on hardware, pending gestures cancelled on topology/sleep changes.
- **Read-only DUML layer (`smb-dji::duml`)** — v1/v2 frame parser, passive status/identity/level/keepalive decoders, version/model detection, single allow-listed `build_get_version_v2` builder, `UnknownFrameTracker`.
- **Receiver access (`smb-dji`)** — `ReceiverAdapter` trait, `MockReceiverAdapter`, zero-driver HID COL01 reader (`smb-dji::live`), optional passive WinUSB Bulk reader (`smb-dji::bulk`) with unbound guide and no automatic driver changes.
- **Bridge engine (`smb-dji::engine`)** — end-to-end pipeline with `ActionTarget`, `ListenGuard`, Dry-Run, and `TargetResult::{Confirmed, Unconfirmed, Rejected}`.
- **Skydive integration (`smb-skydive`)** — UI Automation state detection limited to `Skydive.exe` top-level windows (`Unknown` on ambiguity), user-configured launch shortcut via `SendInput`, `SkydiveController` for start/stop listening and stop task.
- **Tray-resident app (`smb-app`)** — Win32 window with an embedded WebView2 dark UI (dashboard / settings / diagnostics tabs), Per-Monitor-V2 DPI awareness, Japanese UI, TX cards, audio-path badge, Listen-Guard banner, attribution-risk confirmation, safe exit, atomic config storage under `%LOCALAPPDATA%\SkydiveMicBridge\config.json`, opt-in autostart (initial OFF), `--self-check` read-only smoke.
- **Smart single press** — single press stops a running Skydive task when `smart_single_press` is ON (default), legacy no-op when OFF; `Unknown` is always a no-op.
- **DJI Volume-Up suppression (opt-in, default OFF)** — lock-free `VolumeSuppressionGate` (120 ms, single-use, 50 ms LL-before-HID observation) and dedicated-thread `WH_KEYBOARD_LL` hook with `UnhookWindowsHookEx` on OFF/pause/exit; never installed on mock/`--self-check` paths.
- **Diagnostics CLI (`smb-diag`)** — `probe`, `watch-hid`, `probe-skydive`, `watch-bulk` (with `--allow-get-version`, `--full-serial`), `export-report` (serials masked, no audio).
- **Documentation and CI** — Japanese and English READMEs, architecture/safety/compatibility/protocol docs, third-party notices with full license texts and per-crate copyright notices (`THIRD_PARTY_NOTICES.md`, `licenses/`), security and contributing guides, GitHub Actions CI (fmt, clippy, test, release build, self-check) and tag-triggered release that attaches the verified binaries, license files, and LF-terminated SHA-256 checksums.

### Verified on real hardware

- Standard RX `2CA3:4015`: HID COL01 lower link-button single press (`06 01` → `06 00`, `Consumer: Volume Increment 0x00E9` within 1–3 ms).
- Rapid double press is not emitted over HID by the hardware.
- Single-unit operation with a Normal-mode TX coexists with ordinary microphone use.
- `smb-app.exe --self-check` exits 0 with `HKCU\...\Run`, PnP state, and audio configuration unchanged.
- Live GUI smoke: HID COL01 attach, WinUSB-unbound display, suppression hook install/uninstall, safe exit 0.

### Unverified in this release

- Mobile RX `2CA3:4011`, `2CA3:4115`, DJI Mic 3.
- Real Bulk traffic after WinUSB binding to MI_04/MI_06.
- Real UI Automation interaction with a launched `Skydive.exe` and real `SendInput` shortcut sending.
- Two simultaneous TXs on hardware.
- Actual suppression of a real Volume-Up key press.
- Real autostart registry ON/OFF writes.
- Audio-routing separation (stereo / Safety Track) on hardware.

