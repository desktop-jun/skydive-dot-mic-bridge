# Security Policy

Skydive Mic Bridge is a local desktop tool that reads DJI receiver input and drives a target application (Skydive) through documented Windows APIs. Its own code has no network functionality, no telemetry, and no updater. The window is rendered by the installed Microsoft Edge WebView2 Runtime; the embedded page loads nothing remote, but traffic made by the runtime itself has not been verified.

## Supported versions

| Version | Supported |
| --- | --- |
| 0.1.x (current) | Yes |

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

**If you believe the app is writing to DJI hardware, Windows audio, or drivers:** click **"安全終了 / Safe exit"** (or right-click the tray icon → exit) and, if necessary, end `smb-app.exe` in Task Manager. If the suppression hook was enabled and you cannot exit normally, signing out or rebooting removes the hook. Then report the issue with the exact steps you took.

## In scope

- Any code path that transmits a DUML command other than the allow-listed read-only Get version (`0x00/0x01`), or that can be made to do so.
- Any code path that installs/replaces a driver, changes Windows audio settings or the default microphone, or performs firmware/DFU operations.
- The keyboard hook (`WH_KEYBOARD_LL`, opt-in Volume-Up suppression) suppressing keys other than `VK_VOLUME_UP`, remaining installed after OFF, control OFF or exit, or being installed on the mock/`--self-check` path.
- Fail-open behaviour in attribution (acting on `Ambiguous`/`Unknown`), or actions on upper-button/long-press events.
- Unintended process injection, clicking outside the Skydive window, or fixed-coordinate clicks.
- Local file handling issues (e.g. unsafe path handling in diagnostics export) and corrupted-config handling that could change safety defaults.
- Denial of service of the bridge itself (e.g. a panic loop) that could leave the hook installed.
- **The minimal elevated helper (`smb-skydive-helper.exe`)**: accepting any verb beyond Ping / Snapshot / Invoke (start/stop listening, stop task) / Shutdown; accepting HWNDs, coordinates or element names; leaking task-title strings over the pipe or into logs; allowing a different user SID or a process other than the parent to connect; failing to exit when the parent exits or the pipe closes (orphan); or doing anything beyond Skydive control while elevated (hooks, HID, network, file writes).

## Out of scope

- Vulnerabilities in DJI hardware/firmware, Skydive, Windows, or third-party drivers.
- Issues that require an attacker with code execution or administrator rights on the same machine.
- Antivirus false-positive reports caused by generic keyboard-hook heuristics. Note: with suppression OFF (default) and under `--self-check`, no hook is installed by design; the only `SetWindowsHookExW` call is in `crates/smb-app/src/volume_hook.rs`.
- Missing features or unverified behaviours already documented as **Unverified** in [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).

## Security design notes

- **No network code in this project.** No HTTP client, socket, updater, or telemetry. The WebView2 page blocks navigation, new windows and downloads, and its CSP allows no remote resources.
- **Type-level allowlist.** The only frame builder is `build_get_version_v2`; only `AllowlistedCommandFrame` values can be sent.
- **Mock path has no hook.** `MockReceiverAdapter::volume_suppression_gate()` returns `None`.
- **Clean hook teardown.** The hook thread exits on `WM_QUIT` and calls `UnhookWindowsHookEx`; `Drop` also stops it; `Shutdown` stops it before exit.
- **Autostart is opt-in.** Initial OFF; only the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value is used.
- **Config corruption fails safe.** Corrupt or legacy JSON falls back to safe defaults (`smart_single_press = true`, `suppress_dji_volume_up = false`, `auto_start = false`, `double_press_verified = false`).
- **Minimal elevated helper isolation.** `Skydive.exe` runs at High integrity with `UIAccess`, so `smb-app.exe` (normal privilege) cannot invoke its controls (UIPI). Only Skydive control is split into a **minimal separate executable**, `smb-skydive-helper.exe`. `smb-app.exe` itself never elevates and never asks for elevation except when the user presses "Skydive に接続…". The helper is launched with `ShellExecuteExW("runas", SW_HIDE)` from the same folder as `smb-app.exe` and never receives the app's config, HID, hook or WebView2 code (its direct dependencies are `serde`, `serde_json`, `smb-core` and `smb-skydive` only; `windows` comes in transitively through `smb-skydive`, and it has no `wry`/WebView2, no HID, no network, no file writes).
- **Named-pipe hardening.** Pipe name `\\.\pipe\smb-skydive-helper-<random 16 bytes>`; DACL restricted to the current user SID (`D:P(A;;GA;;;<sid>)`); `FILE_FLAG_FIRST_PIPE_INSTANCE`; `PIPE_REJECT_REMOTE_CLIENTS`; a single instance; a one-time 32-byte random token (BCryptGenRandom) compared in constant shape; the server verifies the connecting client PID equals the helper process it launched and that the user SID matches; the helper verifies the pipe server PID equals `--parent-pid` and that the user SID matches, then handshakes the token before any request. On mismatch both sides disconnect/exit immediately.
- **Helper protocol allowlist.** Only Ping / Snapshot / Invoke(`StartListening` | `StopListening` | `StopTask`) / Shutdown. No HWND, coordinates or element names are accepted. The helper re-checks Skydive's state (the same `WindowsSkydiveUia` preconditions and settle policy as the single-shot CLI) immediately before invoking.
- **No title leakage.** The helper state (`UiSnapshot`) contains only caption/element-name **kinds**, never title strings; the pipe carries no window titles, and neither side logs them. The token and pipe name are never printed.
- **Helper lifetime.** The helper watches the parent process handle and exits immediately when the parent exits or the pipe is closed (no orphans). `smb-app.exe` sends `Shutdown`, disconnects and (if still alive) terminates the helper on Disable, Shutdown, safe exit and `Drop`.
- **Residual risk: unsigned local elevation.** This is an unsigned local build. Running the elevated helper shows the UAC prompt, but Windows cannot verify a publisher; a user who approves the prompt grants administrator rights to the helper binary. The helper's own code is limited to the four verbs and Skydive button invocation, but an attacker who can replace the helper binary in the app folder before the user presses the button could obtain the same elevation. Keep the binaries in a user-writable-only location, do not run from an untrusted folder, and verify file hashes if distributing.

## Limitations of these claims

- Real-device verification is partial; see [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).
- `WH_KEYBOARD_LL` is a system-wide low-level hook. Its callback is deliberately lock-free and only inspects `WM_KEYDOWN` + `VK_VOLUME_UP`, but behaviour can be affected by other software on the machine.
- "No hardware writes" is a property of this source tree; third-party tools you run yourself are outside its control.
