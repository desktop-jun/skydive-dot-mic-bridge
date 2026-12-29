# Skydive Mic Bridge

[日本語 README](README.md) | [Architecture](docs/ARCHITECTURE.md) | [Safety](docs/SAFETY.md) | [Compatibility](docs/COMPATIBILITY.md) | [Protocol Notes](docs/PROTOCOL_NOTES.md)

![Home screen preview (mock data)](docs/images/home-light.png)

*Preview rendered with mock data. The real screen may differ slightly.*

## First three steps

1. **Connect** — start `smb-app.exe` and press **"Skydive に接続…"** on the Home screen (administrator confirmation on first use). No extra file is needed: `smb-app.exe` is self-contained.
2. **Permit** — press **"許可を始める…"** and within 60 seconds press the mic's lower button once.
3. **Start and stop with the lower button** — Skydive starts listening. Press the lower button again (or **"停止"** on screen) to stop.

- The permission can be revoked at any time with **"許可を取り消す"**.
- One file is enough: `smb-app.exe` (the app). `smb-diag.exe` (read-only diagnostics) and `smb-skydive-helper.exe` (optional single-shot CLI for development and diagnostics) are extras.
- Supported platform: Windows 11 x64. The binaries are **not code-signed**.
- Verify a download against `SHA256SUMS.txt`: `Get-FileHash -Algorithm SHA256 .\smb-app.exe`

A lightweight, local-only, tray-resident bridge between the **DJI Mic Mini 2S** (standard receiver `2CA3:4015`) and **Skydive for Windows**.

It reads the receiver's lower link-button presses from HID (Consumer Control) and turns presses from a receiver you have permitted (or a mic you switched ON) into Skydive start/stop/stop-task actions. **No driver changes are required**, and the tray application `smb-app.exe` is a single executable. Its window is rendered by the Microsoft Edge WebView2 Runtime that ships with Windows 11; the page is embedded in the binary and no remote content is loaded. The UI is in Japanese.

> **Status: 0.2.0 — real-device verification is only partial.**
> Verified on real hardware: single press on the standard RX `2CA3:4015` over HID COL01, `--self-check`, and **`smb-app.exe` → UAC → the minimal helper (named pipe) → starting and stopping listening in the real `Skydive.exe`** with a single press of the lower button (`ListeningStarted` / `ListeningStopped`), together with DJI Volume-Up suppression (9 times in that run; the helper at that time was the separate `smb-skydive-helper.exe`). After the fix for the whole PC becoming slow while the helper is connected, the helper used 0.17 s of CPU time and the PC showed no lag (project hardware check, 2026-12-27).
> The changes made after that check (the "pause" switch removed, the wait for a start extended to 6 s, a start that is seen late still confirmed, a voice session stoppable in more layouts) are covered by unit tests only and **have not been re-checked on hardware**.
> **Unverified:** stopping a task, sending the launch shortcut, mobile RX `2CA3:4011` Bulk (`MI_06`), real Bulk traffic after WinUSB binding, two TXs at once, and the tray blink, balloons and WebView2 release (zero-driver HID single-press operation on mobile RX `2CA3:4011` is verified on hardware, 2026-12-29). See [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).

---

## Contents

- [First three steps](#first-three-steps)
- [What it does](#what-it-does)
- [Five design principles](#five-design-principles)
- [Safety declaration](#safety-declaration)
- [Verified on real hardware vs. limitations and unverified items](#verified-on-real-hardware-vs-limitations-and-unverified-items)
- [Quick start](#quick-start)
- [Read-only diagnostics with smb-diag](#read-only-diagnostics-with-smb-diag)
- [Using smb-app.exe](#using-smb-appexe)
- [Uninstall](#uninstall)
- [Full restore after optional WinUSB binding](#full-restore-after-optional-winusb-binding)
- [Repository layout](#repository-layout)
- [Documentation](#documentation)
- [License](#license)

---

## What it does

> Of the features below, the standard RX `2CA3:4015` HID COL01 single press, starting and stopping listening through the helper, and DJI Volume-Up suppression have succeeded on hardware. Stopping a task, launching Skydive when it is not running and the automatic stop at the time limit are covered by mock/unit tests only (see [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md)).

- **Lower link-button single press → Skydive action.** Permit the receiver once by pressing the lower button ("press to consent"); presses act only while "control Skydive with the lower button" is ON (per mic when WinUSB can identify each TX). The permission covers every mic linked to that receiver.
  - Idle, not listening (`IdleNotListening`) → start listening
  - Listening (`Listening`) → stop listening
  - Task running (`TaskRunning`) → stop the task ("1回押しで起動と開始", default ON)
  - Skydive not running (`NotRunning`) → send the launch shortcut (default `Ctrl+Shift+Space`; can be cleared) to bring it up
  - Unknown (`Unknown`) → **always no-op**
- **Fail-closed TX attribution.** When a TX cannot be identified (two TXs connected, no serial, unregistered, etc.), the bridge refuses to guess and performs no action.
- **Six-colour status** in the window and tray: green (ready), blue (listening; the tray blinks), purple (working), grey (inactive), yellow (needs attention), red (stop not confirmed). A press that does nothing says why.
- **Listening time limit:** listening started by this app stops after 10 minutes by default (configurable or off).
- **Low-memory resident:** hiding the window destroys WebView2 and reopening recreates it (memory saving not measured).
- **Truthful signal path.** The button action mode and the actual audio path (mono mix / independent stereo / Safety Track mix / separation unverified) are shown separately.
- **Automatic DJI Volume-Up suppression (no setting).** While the lower button can operate Skydive (consented receiver connected and 「下ボタンで Skydive を操作」 ON), the `Consumer: Volume Increment` that the receiver sends on a lower-button press is suppressed automatically. Other keyboards' Volume-Up keys are untouched.
- **Anonymised diagnostics.** Exports a JSON report with serials masked and no audio data.
- **"Skydive に接続…" (connect to Skydive; administrator confirmation).** `Skydive.exe` runs at High integrity with UIAccess, so the normal-privilege `smb-app.exe` cannot drive it through UI Automation (UIPI). In that situation the status says "Skydive に接続していません" and offers a button "Skydive に接続…". Pressing it shows a UAC prompt (first time only) and relaunches **`smb-app.exe` itself in its minimal helper mode (`--skydive-helper`)** elevated (same single file; it runs no single-instance check, GUI, WebView2, HID or settings loading); the app then asks the helper, over a named pipe, for Skydive actions only (start/stop listening, stop task). While the helper is disconnected, pressing the lower button performs no Skydive action (reading and showing state still happens at normal privilege).
- **WASAPI measured badge.** The Skydive card always shows whether Skydive is using the microphone right now ("いま Skydive がマイクを使っています／使っていません／未確認") as measured over Windows WASAPI (the audio path is never changed).

## Five design principles

| Principle | Meaning |
| --- | --- |
| **Zero-Mutation Hardware Contract** | Never performs firmware updates, device setting changes, storage format, clock sync, automatic driver changes, or Windows audio/default-mic changes. Only `PassiveListenOnly` and `DumlV2GetVersion` are allowed at the type level, and Get version is the only command that can actually be transmitted. |
| **Fail-Closed Attribution** | If a TX cannot be identified uniquely, the bridge never guesses; it falls back to `Ambiguous` / no-op. Manual binding is allowed only on explicit user action with exactly one RX and zero TX observations, and is revoked on reconnect, a second RX, sleep resume, or exit. |
| **Truthful Signal Path** | Never conflates mode (Normal/Skydive) with audio routing (mixed/separate). Never labels unverified features as supported. |
| **Evidence-First Capabilities** | Every capability is `Verified`, `Unverified` or `Unsupported`, and only `Verified` capabilities are used for actions. The hardware does not report double press over HID, so the UI offers no setting for it. |
| **Extensible Pipeline** | Six stages: receive → attribution → normalized event → mode gate → gesture → `ActionTarget`. Replacing `ActionTarget` extends the bridge beyond Skydive. |

## Safety declaration

This project **never rewrites the state of DJI hardware or Windows audio and driver settings**. The only things it writes are its own config file under `%LOCALAPPDATA%\SkydiveMicBridge` and the autostart registry value when the user explicitly enables it (the complete list is in [docs/SAFETY.md](docs/SAFETY.md), "What the tool does write").

**Never done**

- DJI firmware updates, DFU/bootloader operations
- DJI device setting changes (clock sync `0x0033`, setting writes `0x5B/0x01`, TX storage format `0x0007`, etc.)
- Automatic Windows driver changes or replacement (WinUSB is never bound automatically)
- Windows audio settings or default microphone changes
- Process injection, private APIs, fixed-coordinate clicks
- Assigning AI actions to the upper (power/record) button
- Interfering with Normal-mode TX presses or other keyboards' Volume-Up key

**When control is switched off, and on exit**

- There is one switch for the button: "下ボタンで Skydive を操作" (control Skydive with the lower button). The separate "pause" switch that used to sit in the header did the same thing twice and was removed. With the switch OFF the mic is an ordinary microphone.
- The Volume-Up suppression hook (`WH_KEYBOARD_LL`) is automatic (no setting) and installed only while 「下ボタンで Skydive を操作」 is ON, a press would actually be acted on (consented receiver connected), and the GUI is running. It is always removed with `UnhookWindowsHookEx` when the switch is turned OFF, when consent is revoked, when the receiver disconnects and on exit (while Skydive cannot be operated, Volume-Up works as usual).
- Switching the control OFF attempts to stop a listening session this app started.
- `--self-check`, unit tests, and the mock path structurally never install the hook (no gate exists there).
- Autostart at Windows logon is **OFF by default**. The app touches `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` only when the user explicitly enables it, and removes the value when disabled.

**Promise of the minimal elevated helper (`smb-app.exe --skydive-helper`)**

Only Skydive control is split into a **minimal background mode**. `smb-app.exe` stays a single file and never elevates on a normal launch.

- Start and connect: pressed "Skydive に接続…" only relaunches the same `smb-app.exe` with `--skydive-helper --pipe <name> --parent-pid <pid> --token <token>` via `ShellExecuteExW("runas")` (UAC prompt on first use). In that mode it skips the single-instance check, GUI, WebView2, HID and settings loading entirely and only serves the named-pipe loop. The pipe is `\\.\pipe\smb-skydive-helper-<random>` with a DACL limited to the **current user SID**, `FILE_FLAG_FIRST_PIPE_INSTANCE` and `PIPE_REJECT_REMOTE_CLIENTS`, and a one-time random token handshake. The helper verifies that the server PID equals `--parent-pid` and that it is the same user SID before connecting. When the parent process exits or the pipe is closed, the helper exits immediately (no orphans). `smb-app.exe` always sends `Shutdown` and disconnects on exit and safe exit.
- Only **four verbs** are accepted: Ping / Snapshot / Invoke (Idle → start listening, Listening → stop listening, stop task) / Shutdown. It never accepts HWNDs, coordinates or element names, and re-checks Skydive's state immediately before invoking.
- Task titles and similar strings never travel over the pipe or into logs (the helper's state contains only the window caption's `TitleKind`).
- Direct dependencies are `serde` / `serde_json` / `smb-core` / `smb-skydive` only (`windows` comes in transitively through `smb-skydive`); no WebView2 (`wry`), HID, network or file writes. Because this helper mode is embedded in `smb-app.exe`, it is built from the same crate (same dependencies) as the app. `smb-skydive-helper.exe` is an optional development/diagnostic tool that exposes the same implementation as a single-shot CLI (`snapshot` / `invoke` / `serve-pipe`).
- **Residual risk (unsigned local elevation):** this project is an unsigned local build. Running the elevated helper shows the Windows UAC prompt, but there is no code-signing publisher guarantee. Check where the binaries came from and only press "Yes" when you expect the prompt. The helper runs with administrator privilege as approved by UAC, but can only use the four verbs above and the Skydive button action (UI Automation Invoke).

**We do not claim "absolutely safe"**

- Software defects and OS/driver behaviour are not warranted. These documents distinguish what the tool **structurally does not do** from what depends on your environment (Skydive UI changes, Windows keyboard-hook behaviour, etc.).
- The hook uses only the documented Win32 API (`WH_KEYBOARD_LL`), but antivirus products may flag keyboard hooks. With suppression OFF and under `--self-check`, no hook is installed by design (see [SECURITY.md](SECURITY.md)).

## Verified on real hardware vs. limitations and unverified items

### Verified on real hardware (standard RX `2CA3:4015`, single unit, as of 2026-12)

- A single lower link-button press delivers `06 01` on HID COL01 (UsagePage `0x000C` / Usage `0x0001`, ReportID `0x06`), followed 1–3 ms later by `06 00` (`Consumer: Volume Increment 0x00E9`).
- The COL01 report is only 2 bytes and contains **no TX identifier** (it is an RX-level event).
- A rapid double press was **not emitted over HID by the hardware** (so double press is treated as unverified and is not used by default).
- In single-unit operation, a TX left in Normal mode can still be used as an ordinary microphone alongside Skydive.
- A single press with the green light and DJI Volume-Up suppression succeeded on hardware. A rapid double press produced no reaction, and putting the mic in or out of the case produced no HID COL03 event (project hardware check, 2026-12; not re-checked with the current build).
- `smb-app.exe --self-check` exits 0 and leaves `HKCU\...\Run`, DJI PnP state, and Windows audio configuration unchanged.
- GUI smoke on the live path confirmed RX detection, HID COL01 connection, display while WinUSB is unbound, and suppression-hook install → OFF → unhook → safe exit (exit 0) in the log.
- The standalone single-shot CLI of the minimal elevated helper `smb-skydive-helper.exe` confirmed both `invoke mic` (Idle → Listening) and `invoke stop` (Listening → Idle) against the real `Skydive.exe` (exit 0). `snapshot` is read-only and exits 0 (`--self-check`: 56 checks passed).
- **`smb-app.exe` → UAC → the minimal helper (named pipe) → the real `Skydive.exe`: a single press of the lower button started and stopped listening** (`ListeningStarted` / `ListeningStopped` in the log). DJI Volume-Up suppression worked 9 times in the same run (project hardware check, 2026-12-27; the helper at that time was the separate `smb-skydive-helper.exe`).
- After the fix for the whole PC becoming extremely slow while the helper is connected, the helper used 0.17 s of CPU time in the same setup and the PC showed no lag (same check).
- The same log showed Skydive taking 2.5–4 s from "Starting voice…" to "Listening": with the 2.5 s wait of that build, 4 of 5 starts were reported as "could not be confirmed" just before listening began. The wait is now 6 s, and a start that is seen after the wait is still confirmed (not re-checked on hardware after this change).

### Limitations / unverified items (Unverified)

- **Mobile RX `2CA3:4011`**: zero-driver HID (`MI_00 COL01`, 3-byte input report) lower-button single-press operation is verified on hardware (2026-12-29); `MI_06` Bulk (v1 heartbeat) is not tested on hardware.
- **`2CA3:4115` / DJI Mic 3 (same PID `4015`, `DM303_RX`)**: not tested on hardware.
- **Bulk traffic after WinUSB binding**: the real MI_04 is unbound (Code 28); 14-char serial, battery and audio-mode retrieval over Bulk are covered by mock tests only.
- **The final build**: the hardware check above was made with the build before the "pause" switch was removed, the start wait became 6 s and a late start became confirmable. After the single-binary change (launching `smb-app.exe` itself with `--skydive-helper` elevated), the embedded helper mode and the named-pipe round trip are covered by automated tests only. None of these were re-verified on hardware.
- **Stopping a task ("1回押しで起動と開始"), sending the launch shortcut, the automatic stop at the time limit**: mock tests only.
- **Two simultaneous TXs on hardware**: mock tests only.
- **Tray and parts of the window**: the window was launched on hardware and the blue "listening" state was seen. Each of the six tray colours, the blue blink, balloons, WebView2 destroy/recreate and the tray menu item for the control switch are unit-tested only.
- **Double press / long press**: the hardware does not report them over HID. The double-press setting was removed from the UI.
- **Autostart registry write**: mock tests only (`--self-check` confirms no change).
- **Audio routing separation (stereo / Safety Track)**: not verified on hardware; the UI shows "separation unverified".

## Quick start

### Requirements

- Windows 11 x64 (Windows 10 is unverified)
- Microsoft Edge WebView2 Runtime (preinstalled on Windows 11)
- Built and tested with Rust 1.100 (2021 edition, required only when building from source)
- DJI Mic Mini 2S standard receiver (`VID_2CA3` / `PID_4015`)
- Skydive for Windows (starting and stopping listening were verified on real hardware; stopping a task and the launch shortcut are unverified. State detection targets only the top-level window of `Skydive.exe`)

### Build and verify

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace

# Read-only smoke: no GUI, mock path, config init and safe exit only.
.\target\release\smb-app.exe --self-check
# Exit code 0 means pass (GUI subsystem: stdout is not visible).
```

Outputs:

- `target\release\smb-app.exe` — tray-resident app. **This single file is all you need** (approx. 2 MiB; WebView2 processes use additional memory while the window is shown). Pressing "Skydive に接続…" relaunches the same `smb-app.exe` elevated with `--skydive-helper` as the helper
- `target\release\smb-skydive-helper.exe` — optional. The same implementation as a single-shot CLI (`snapshot` / `invoke` / `serve-pipe`) for development and diagnostics; **`smb-app.exe` works without it**
- `target\release\smb-diag.exe` — read-only diagnostic CLI (approx. 1.14 MiB)

## Read-only diagnostics with smb-diag

`smb-diag.exe` never sends commands to the DJI device and never touches drivers, audio settings, or firmware. The only exception is `watch-bulk --allow-get-version`, which explicitly sends one allow-listed, read-only Get version request.

| Command | Purpose |
| --- | --- |
| `smb-diag probe` | Show DJI HID collections, PnP device states, and Windows capture endpoints |
| `smb-diag watch-hid --seconds 30` | Monitor DJI HID collections and Windows Raw Input, printing reports in hex |
| `smb-diag probe-skydive` | Dump the UI Automation tree of a running `Skydive.exe` (says so if not running) |
| `smb-diag watch-bulk --seconds 30` | Passively monitor Bulk IN only if MI_04 / MI_06 is bound to WinUSB; otherwise explain without changing drivers |
| `smb-diag watch-bulk --seconds 30 --allow-get-version` | As above, plus one allow-listed read-only Get version request |
| `smb-diag export-report --out report.json` | Write an anonymised JSON diagnostics report (serials masked) for GitHub issues |

## Using smb-app.exe

1. Start `target\release\smb-app.exe`; it stays in the notification area and opens the dashboard.
2. Click "許可を始める…" on the Home view, then press the lower button on your mic once while it waits (that press does not operate Skydive).
3. When the status says "Skydive に接続していません", press **"Skydive に接続…"** (connect to Skydive). A UAC prompt appears (first time only). Once approved, the Skydive group shows "接続済み" and the lower button can operate Skydive (if you cancel, it stays disconnected and the lower button performs no Skydive action). "切断" disconnects at any time.
4. Afterwards toggle "下ボタンで Skydive を操作" ON/OFF (this is also how to stop the button from acting; the tray menu has the same item). "許可を取り消す" revokes the permission.
5. The Skydive group's "マイクの使用" row (使用中／未使用／未確認) is the WASAPI-measured microphone usage of Skydive (it honestly says "未確認" when measurement is unavailable).
6. **To tell two TXs apart:** optionally bind WinUSB to MI_04 so the passive Bulk path can read the 14-character serial (the app never changes drivers itself). A card appears for each observed mic.
7. The window has three views, switched in the toolbar. Hover the small "?" next to an item for its explanation.
   - "ホーム" (Home): the current status and what a press would do now, the last press result, the Skydive group (connection, state, microphone use) and the mic-button group (ON/OFF and permission).
   - "設定" (Settings): launch shortcut (default `Ctrl+Shift+Space`, as shown in the Windows Skydive tooltip; click and press a key combination to record another, or use the default/clear buttons), "1回押しで起動と開始" (ON), automatic stop of listening (10 min; pick 5 / 10 / 30 minutes, Off or a custom number of minutes from the popup), autostart (OFF). The heading "安全" holds only the listening auto-stop; DJI lower-button Volume-Up is suppressed automatically with no setting (stated in a footnote at the bottom of the settings tab).
   - "診断" (Diagnostics): Dry-Run, detection methods and optional WinUSB guide, capability status, log, anonymised log copy and diagnostic JSON.
8. Exit with the "安全終了" (safe exit) button on the diagnostics tab, or the tray menu. The window close button only hides the window to the tray.
9. Settings are stored in `%LOCALAPPDATA%\SkydiveMicBridge\config.json`. If the file is corrupt, the app falls back to safe defaults and logs a warning.

## Uninstall

1. Confirm autostart is OFF in the dashboard (toggle it OFF if it was ON).
2. Click "Safe exit" (the suppression hook, if active, is unhooked).
3. Delete `smb-app.exe` (and `smb-diag.exe` / `smb-skydive-helper.exe` if you chose to keep them); the helper mode runs only while launched by `smb-app.exe` and is shut down and disconnected on exit, so no process remains.
4. To remove settings too, delete `%LOCALAPPDATA%\SkydiveMicBridge` (config and diagnostics output).
5. If you optionally bound WinUSB, restore it with the next section.

The app leaves no service, no resident or kernel driver, and no registry entries other than the explicit autostart value.

## Full restore after optional WinUSB binding

The app never binds WinUSB itself. If you bound WinUSB to **the MI_04 (or MI_06) child interface only** with an optional tool (e.g. Zadig), here is how to undo it. **Do not uninstall MI_01 (audio) or the whole composite device.**

1. Exit the app ("Safe exit") and confirm autostart is OFF.
2. Open Device Manager (Win + X → Device Manager).
3. Under "Universal Serial Bus devices" or "Other devices", right-click the MI_04 (`com.dji.mic`) / MI_06 child interface whose hardware IDs contain `VID_2CA3` → "Uninstall device".
4. Check "Delete the driver software for this device" and uninstall.
5. Choose Action → "Scan for hardware changes" (or unplug and replug the USB cable).
6. Confirm in Device Manager that MI_04 / MI_06 is back to its original state (no driver installed / Code 28) and that the MI_01 audio input (DJI Wireless Mic Rx) is still present as before.

## Repository layout

```
crates/
  smb-core/     OS-independent domain layer (safety allowlist, TX attribution, modes, events, gestures, capability matrix, config, volume suppression gate)
  smb-dji/      DJI read-only protocol layer (DUML v1/v2 parser, attribution engine, HID COL01 reader, passive WinUSB Bulk, mock adapter)
  smb-skydive/  Skydive integration (UI Automation state detection, launch shortcut, SkydiveController, secure named-pipe IPC, HelperBackedSkydiveUi)
  smb-skydive-helper/  Implementation of the minimal Skydive control helper (the background mode embedded in `smb-app.exe --skydive-helper`, plus the optional single-shot CLI `snapshot` / `invoke` / `serve-pipe`; direct dependencies: serde/serde_json/smb-core/smb-skydive)
  smb-app/      Windows 11 tray GUI (dashboard, config storage, autostart, worker, Volume-Up suppression hook)
  smb-diag/     Read-only diagnostic CLI
docs/           Architecture, safety, compatibility, protocol notes
licenses/       Full license texts for dependencies and reference projects
```

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — crates, six-stage pipeline, state machine, fail-closed attribution, `ActionTarget` extension, `VolumeSuppressionGate`
- [docs/SAFETY.md](docs/SAFETY.md) — non-invasion policy, type-level allowlist, forbidden commands, WinUSB impact and restore, how to verify there is no write path
- [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) — acceptance test table, RX/feature verification matrix, real-device evidence summary
- [docs/PROTOCOL_NOTES.md](docs/PROTOCOL_NOTES.md) — read-only protocol notes and permissively licensed references
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) — reference projects and Rust dependency licences
- [SECURITY.md](SECURITY.md) — vulnerability and hardware-safety reporting policy
- [CONTRIBUTING.md](CONTRIBUTING.md) — development steps, safety rules, anonymised report guide
- [CHANGELOG.md](CHANGELOG.md) — change history

## License

This project is licensed under the [MIT License](LICENSE). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for reference projects and dependency licences.

**GPL-3.0 `piedol/lavdeck` was never referenced, fetched, or used.** Only the three permissively licensed projects (The Unlicense × 2, BSD-2-Clause × 1) and public documentation were referenced.
