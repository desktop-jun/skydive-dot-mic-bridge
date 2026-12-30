# Security Policy

Skydive + Dot Mic Bridge is a local desktop tool that reads DJI receiver input and drives two target applications, Skydive and Dot in the ChatGPT desktop app, through documented Windows APIs. Its own code has no network functionality, no telemetry, and no updater. The window is rendered by the installed Microsoft Edge WebView2 Runtime; the embedded page loads nothing remote, but traffic made by the runtime itself has not been verified.

## Supported versions

| Version | Supported |
| --- | --- |
| 2.0.x (current) | Yes |
| 1.x (Skydive Mic Bridge) and earlier | No. Please update |

## How to report a vulnerability or hardware-safety issue

Please use **GitHub's private vulnerability reporting** (the repository's Security tab → "Report a vulnerability") rather than a public issue. If private reporting is not enabled, open a minimal issue asking for a private channel without disclosing details.

Please include:

- A description of the issue and its impact.
- Affected version/commit and Windows version.
- Steps to reproduce (or a proof of concept).
- Relevant log excerpts with serial numbers removed.
- If you attach diagnostics, generate them with:
  ```powershell
  .\target\release\smb-diag.exe export-report --out report.json
  ```
  `export-report` masks 14-character serial strings and does not include audio data. Still, review the file before attaching it.

**Do not** include real device serial numbers, names, or audio recordings.

**If you believe the app is writing to DJI hardware, Windows audio, or drivers:** click **"安全終了 / Quit"** (or right-click the tray icon → Quit) and, if necessary, end `skydive-dot-mic-bridge.exe` in Task Manager. If the suppression hook was installed and you cannot exit normally, signing out or rebooting removes the hook. Then report the issue with the exact steps you took.

## In scope

- Any code path that transmits a DUML command other than the allow-listed read-only Get version (`0x00/0x01`), or that can be made to do so.
- Any code path that installs/replaces a driver, changes Windows audio settings or the default microphone, or performs firmware/DFU operations.
- The keyboard hook (`WH_KEYBOARD_LL`, automatic Volume-Up suppression with no setting) suppressing keys other than `VK_VOLUME_UP`, holding a Volume-Up key for longer than its 35 ms limit or delaying any other key, remaining installed after control OFF, receiver disconnect or exit, or being installed on the mock/`--self-check` path.
- Fail-open behaviour in attribution (acting on `Ambiguous`/`Unknown`), or actions on upper-button/long-press events.
- Unintended process injection, operating any window other than Skydive and the verified ChatGPT window, or fixed-coordinate clicks.
- Dot control doing more than it is meant to: starting dictation or sending without Dot's own screen being confirmed, sending after a disconnect, time limit, sleep, control OFF or exit, sending `Ctrl+.` to a window other than the verified ChatGPT window, or saving or logging chat text.
- Local file handling issues (e.g. unsafe path handling in diagnostics export) and corrupted-config handling that could change safety defaults.
- Denial of service of the bridge itself (e.g. a panic loop) that could leave the hook installed.
- **The minimal elevated helper mode (`skydive-dot-mic-bridge.exe --skydive-helper`, also reachable through the optional stand-alone `smb-skydive-helper.exe serve-pipe`)**: accepting any verb beyond Ping / Snapshot / Invoke (start/stop listening, stop task, stop at the composer) / Shutdown; accepting HWNDs, coordinates or element names; leaking task-title strings over the pipe or into logs; allowing a different user SID or a process other than the parent to connect; failing to exit when the parent exits or the pipe closes (orphan); running the single-instance check, GUI, WebView2, HID or settings loading in this mode; or doing anything beyond Skydive control while elevated (hooks, HID, network, file writes).

## Out of scope

- Vulnerabilities in DJI hardware/firmware, Skydive, ChatGPT, Windows, or third-party drivers.
- Issues that require an attacker with code execution or administrator rights on the same machine.
- Antivirus false-positive reports caused by generic keyboard-hook heuristics. Note: while the lower button is not in effect (control OFF, no receiver or more than one) and under `--self-check`, no hook is installed by design; the only `SetWindowsHookExW` call is in `crates/smb-app/src/volume_hook.rs` (`WH_KEYBOARD_LL`, automatic Volume-Up suppression with no setting).
- Missing features or unverified behaviours already documented as **Unverified** in [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).

## Security design notes

- **No network code in this project.** No HTTP client, socket, updater, or telemetry. The WebView2 page blocks navigation, new windows and downloads, and its CSP allows no remote resources.
- **Type-level allowlist.** The only frame builder is `build_get_version_v2`; only `AllowlistedCommandFrame` values can be sent.
- **Read-only device access in the app.** The app reads the receiver through Windows HID only (`LiveReceiverAdapter::start_hid_only`): it opens no Bulk session and creates no sender. The Get version frame above can only be sent by `smb-diag watch-bulk --allow-get-version`.
- **Mock path has no hook.** `MockReceiverAdapter::volume_suppression_gate()` returns `None`.
- **Bounded hook.** The callback acts only on a `VK_VOLUME_UP` key press. It may wait up to 35 ms for the matching HID report, well below the 300 ms default of Windows' `LowLevelHooksTimeout`, and then lets the key through. Every other key is passed on at once.
- **Clean hook teardown.** The hook thread exits on `WM_QUIT` and calls `UnhookWindowsHookEx`; `Drop` also stops it; `Shutdown` stops it before exit.
- **Autostart is opt-in.** Initial OFF; only the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value is used.
- **Config corruption fails safe.** Corrupt or legacy JSON falls back to safe defaults (`smart_single_press = true`, `suppress_dji_volume_up = true`, `auto_start = false`, `double_press_verified = false`). Volume-Up suppression is automatic (no setting); an explicit legacy `suppress_dji_volume_up: false` still deserialises but the app forces `true` on load.
- **No permission step.** The lower button of a single connected receiver works from the start, and a corrupt or missing config also leaves it on. **Use the lower button** turns it off per receiver connection. While two or more receivers are connected, a press does nothing.
- **Dot control runs unelevated.** It accepts only a top-level `Chrome_WidgetWin_1` window that belongs to a process named `ChatGPT.exe` (one from the OpenAI app package is preferred), checks that again before each step, finds controls by fixed names through UI Automation, and presses each one at most once per step. The only keys it sends are ChatGPT's own `Ctrl+.` shortcut, once, when the sidebar entry did not open Dot, that window is in front and no modifier key is held. The elevated helper never touches ChatGPT.
- **Minimal elevated helper isolation (single binary).** `Skydive.exe` runs at High integrity with `UIAccess`, so `skydive-dot-mic-bridge.exe` (normal privilege) cannot invoke its controls (UIPI). Only Skydive control is split into a **minimal background mode embedded in the same single `skydive-dot-mic-bridge.exe`**. `skydive-dot-mic-bridge.exe` never elevates on a normal launch and never asks for elevation except when the user presses "Skydive に接続… / Connect to Skydive…"; pressing it relaunches `skydive-dot-mic-bridge.exe` itself as `skydive-dot-mic-bridge.exe --skydive-helper --pipe <name> --parent-pid <pid> --token <token>` via `ShellExecuteExW("runas", SW_HIDE)`. That mode branches at the very top of `main.rs` — before the single-instance check, GUI, WebView2, HID and settings loading — and only runs the named-pipe server loop, so it never opens a window or touches the config, HID, hook or WebView2 code. The helper implementation lives in the `smb-skydive-helper` crate (direct dependencies `serde`, `serde_json`, `smb-core`, `smb-skydive` only; `windows` comes in transitively through `smb-skydive`; no `wry`/WebView2, no HID, no network, no file writes); the embedded mode is therefore compiled with the app's own dependencies. `smb-skydive-helper.exe` is only an optional single-shot CLI for development and diagnostics and is not needed next to `skydive-dot-mic-bridge.exe`.
- **Named-pipe hardening.** Pipe name `\\.\pipe\SkydiveDotMicBridge-skydive-helper-<random 16 bytes>`; DACL restricted to the current user SID (`D:P(A;;GA;;;<sid>)`); `FILE_FLAG_FIRST_PIPE_INSTANCE`; `PIPE_REJECT_REMOTE_CLIENTS`; a single instance; a one-time 32-byte random token (BCryptGenRandom) compared in constant shape; the server verifies the connecting client PID equals the helper process it launched and that the user SID matches; the helper verifies the pipe server PID equals `--parent-pid` and that the user SID matches, then handshakes the token before any request. On mismatch both sides disconnect/exit immediately.
- **Helper protocol allowlist.** Only Ping / Snapshot / Invoke(`StartListening` | `StopListening` | `StopTask` | `StopComposer`) / Shutdown. No HWND, coordinates or element names are accepted. The helper re-checks Skydive's state (the same `WindowsSkydiveUia` preconditions and settle policy as the single-shot CLI) immediately before invoking.
- **No title leakage.** The helper state (`UiSnapshot`) contains only caption/element-name **kinds**, never title strings; the pipe carries no window titles, and neither side logs them. The token and pipe name are never printed.
- **Helper lifetime.** The helper watches the parent process handle and exits immediately when the parent exits or the pipe is closed (no orphans). `skydive-dot-mic-bridge.exe` sends `Shutdown`, disconnects and (if still alive) terminates the helper on Disconnect, Shutdown, Quit and `Drop`.
- **Residual risk: unsigned local elevation.** The released executable is unsigned. Running the elevated helper mode shows the UAC prompt, but Windows cannot verify a publisher; a user who approves the prompt grants administrator rights to the helper mode of `skydive-dot-mic-bridge.exe` (the same binary as the dashboard). The elevated mode is limited to the verbs above and Skydive button invocation and skips the single-instance check, GUI, WebView2, HID and settings, but an attacker who can replace `skydive-dot-mic-bridge.exe` in the app folder before the user presses the button could obtain the same elevation. Keep the binary in a user-writable-only location, do not run from an untrusted folder, and verify file hashes if distributing.

## Limitations of these claims

- Real-device verification is partial; see [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).
- `WH_KEYBOARD_LL` is a system-wide low-level hook. Its callback only inspects presses of `VK_VOLUME_UP` and holds such a key for at most 35 ms, but behaviour can be affected by other software on the machine.
- "No hardware writes" is a property of this source tree; third-party tools you run yourself are outside its control.
