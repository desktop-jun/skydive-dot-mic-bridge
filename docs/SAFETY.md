# Safety Policy

This document describes what Skydive Mic Bridge is structurally prevented from doing, what it does write, how to verify the absence of hardware write paths, and how to restore an optional WinUSB binding.

> Scope note: "never" statements below refer to this codebase as shipped. They are enforced by types, module boundaries, and tests — see [Verifying that no write path exists](#verifying-that-no-write-path-exists).

## 1. Hardware non-invasion policy

The bridge treats the DJI receiver and transmitters as **read-only telemetry sources**.

| Category | Policy |
| --- | --- |
| Firmware / DFU / bootloader | Never performed. No firmware image handling, no DFU commands, no reset commands. |
| Device settings | Never changed. Noise cancelling, gain, audio mode, LEDs, safety track, mute, recording, vibration, etc. have no host-to-device code path. |
| Clock sync (`0x0033`) | Never sent. It writes internal-recording timestamps and is listed as forbidden. |
| TX storage format (`0x0007`) | Never sent. Irreversible data loss; listed as forbidden. |
| Windows drivers | Never installed, replaced, bound, or unbound automatically. WinUSB must be bound manually by the user, only to the MI_04 / MI_06 control interface. |
| Windows audio / default microphone | Never changed. Audio is never routed, muted, or re-configured by this tool. `smb-diag` only reads endpoint information. |
| Other processes | No injection, no memory writes, no private APIs. Skydive is driven only through documented UI Automation and an optional `SendInput` launch shortcut (default `Ctrl+Shift+Space`, changeable or removable). |
| Upper button (power/record) | Never assigned to an AI action, by design in `GestureRecognizer`. |
| Normal-mode TX / other keyboards | Normal-mode TX presses are dropped at the mode gate. The keyboard hook only ever considers `VK_VOLUME_UP`, and only suppresses it inside an armed 120 ms window for a verified Skydive TX. |
| Persistence on stop/exit | The keyboard hook is unhooked when the control switch ("下ボタンで Skydive を操作") is turned OFF, when consent is revoked, when the receiver disconnects, and on exit; the auth/standby state does not hold any driver handle or service. |

## 2. Type-level allowlist

The complete set of frame-transmitting operations is defined in `crates/smb-core/src/safety.rs`:

```rust
pub enum AllowedReadOnlyCommand {
    PassiveListenOnly, // sends nothing; listens to unsolicited pushes only
    DumlV2GetVersion,  // cmd_set 0x00, cmd_id 0x01 (read-only version query)
}
```

Enforcement:

- `AllowedReadOnlyCommand::from_command_id` maps only `(0x00, 0x01)` to a command; everything else is `None`.
- `is_forbidden_command_id(cmd_set, cmd_id)` is fail-closed: it returns `false` only for the single allow-listed frame-transmitting pair. Every unknown future command returns `true`.
- `AllowlistedCommandFrame` has private fields. The only constructor, `AllowlistedCommandFrame::new`, returns `None` for:
  - the passive variant,
  - any pair not on the allowlist,
  - a command/pair mismatch.
- The only frame builder in the workspace is `smb_dji::duml::build_get_version_v2(seq)`. The transport layer (`ReceiverAdapter::transmit`, `WinUsbBulkWriter::send_allowlisted`) accepts only `&AllowlistedCommandFrame`. There is no raw-byte send API.
- In practice the default Bulk session sends nothing; `--allow-get-version` (diagnostics) or the app's version probe may send the single Get version frame.

Unit tests in `safety.rs` and `duml.rs` assert the allowlist surface, that every `KNOWN_FORBIDDEN_COMMANDS` entry is forbidden, and that unknown pairs are forbidden.

## 3. Forbidden command list

`KNOWN_FORBIDDEN_COMMANDS` is documentation and test data. The allowlist does not depend on it: anything not explicitly allowed is forbidden.

| `(cmd_set, cmd_id)` | Meaning |
| --- | --- |
| `0x00, 0x33` | Clock sync (writes internal-recording timestamps) |
| `0x00, 0x07` | TX internal storage format (irreversible data loss) |
| `0x5B, 0x01` | Generic setting-write command set |
| `0x00, 0x37` | Noise-cancelling mode |
| `0x00, 0x38` | Noise-cancelling enable |
| `0x00, 0x0F` | Noise-cancelling toggle permission |
| `0x00, 0x03` / `0x03, 0x03` | Low cut |
| `0x00, 0x0A` / `0x03, 0x0A` | Microphone LEDs |
| `0x00, 0x10` | Auto power off |
| `0x00, 0x08` | Audio channel mode (mono / stereo / 4-channel) |
| `0x00, 0x21` | Safety track |
| `0x00, 0x1E` | Clip limiter |
| `0x00, 0x20` | Camera power |
| `0x00, 0x23` | Plug-free speaker |
| `0x00, 0x39` | Transmitter / receiver gain |
| `0x00, 0x26` | Monitoring gain |
| `0x00, 0x27` | Lossless audio |
| `0x00, 0x09` | Mute |
| `0x00, 0x02` | Internal recording start / stop |
| `0x00, 0x0B` | Button recording |
| `0x00, 0x04` | Vibration |
| `0x00, 0x0C` | 32-bit float recording |
| `0x00, 0x2A` | Loop recording |
| `0x00, 0x2B` | Low-battery auto recording |
| `0x00, 0x2E` | Record on power-on |
| `0x00, 0x24` | Clipping control |
| `0x00, 0x2C` | Loudness balance |
| `0x00, 0x29` | Voice tone |

In addition, all firmware update / DFU / bootloader commands and any unlisted command are forbidden by the fail-closed rule. Device-to-host pushes such as `(0x5B, 0x03)` are not commands and are never transmitted by the host; they also evaluate to `is_forbidden_command_id == true`.

## 4. WinUSB scope (MI_04 / MI_06) and restore

### What it is used for

When (and only when) the user has manually bound WinUSB to the receiver's **control child interface**, the app opens it for passive Bulk IN reading to obtain TX serials, battery, audio routing, and model information. This is **optional**; the app works without it using HID COL01 alone.

| Receiver | Interface | Details |
| --- | --- | --- |
| Standard RX `2CA3:4015` / `2CA3:4115` | MI_04 (`com.dji.mic`) | Interface 4, alt setting 1, Bulk endpoints discovered from descriptors (e.g. `0x04` OUT / `0x84` IN) |
| Mobile RX `2CA3:4011` | MI_06 | Interface 6, alt setting 0, Bulk endpoints discovered from descriptors (e.g. `0x06` OUT / `0x86` IN) |

### Impact scope

- **Only the selected control child interface** is affected. On real hardware, MI_04 was observed unbound (Code 28) while MI_01 (USB Audio Class microphone) worked normally.
- **MI_01 audio is not touched.** The Windows capture endpoint (e.g. "DJI Wireless Mic Rx", 2ch 48 kHz/24-bit on the test machine) continues to use the standard `usbaudio` driver.
- **The composite parent device is not replaced.** Do not bind WinUSB to the whole composite device or to MI_01.
- If WinUSB is **not** bound, the app does not call any driver install/replace API and does not prompt to do so; it reports the unbound state in the dashboard/diagnostics.
- The reference tool instructions for this optional step come from the publicly documented `miccontrol.app` guidance (Zadig → WinUSB on the control interface). **The authors did not perform the WinUSB binding or real Bulk verification during this phase**; treat real Bulk behaviour after binding as **unverified**.

### Six-step restore

1. Exit the app ("安全終了") and confirm autostart is OFF.
2. Open Device Manager (Win + X → Device Manager).
3. Under "Universal Serial Bus devices" or "Other devices", right-click the MI_04 (`com.dji.mic`) or MI_06 child interface whose hardware IDs contain `VID_2CA3` → "Uninstall device".
4. Check "Delete the driver software for this device" and confirm.
5. Choose Action → "Scan for hardware changes" (or unplug/replug the USB cable).
6. Verify that MI_04 / MI_06 is back to its original state (driver not installed / Code 28) and that MI_01's audio input is still present and working.

Only if steps 3–4 are not available (e.g. the interface is hidden), enable View → Show hidden devices or use `pnputil /enum-devices /connected` to locate the child interface. Never uninstall the parent composite device as a shortcut.

## 5. Volume-Up suppression hook safety

The automatic Volume-Up suppression is the only keyboard hook in the project:

- **Automatic, no setting:** `suppress_dji_volume_up` is always enabled (`true` by default) and is not shown as a setting. It is active only while Skydive can be operated; the settings tab shows only a one-line footnote, with no toggle or confirmation dialog. An older `config.json` containing `false` still deserialises but the app forces `true` on load.
- **Installation conditions:** only when the control switch ("下ボタンで Skydive を操作") is ON and a press would actually be acted on (consented receiver connected), the app is in live GUI mode, and shutdown has not started. When control is OFF, consent is missing or the receiver is disconnected, the hook is not installed (and is removed if present). There is no separate pause switch. `--self-check`, tests, and the mock fallback use an adapter whose `volume_suppression_gate()` is `None`, so the gate and hook are structurally absent.
- **Minimal interception:** the low-level keyboard hook callback only acts on `WM_KEYDOWN` with `vkCode == VK_VOLUME_UP (0xAF)` and only returns "handled" when the lock-free gate reports an armed, single-use 120 ms pulse. Every other key and state goes straight to `CallNextHookEx`. There are no locks, allocations, or blocking calls in the callback.
- **Clean removal:** stopping posts `WM_QUIT` to the dedicated hook thread, joins it, and the thread calls `UnhookWindowsHookEx` when its message loop exits. `Drop` also calls stop. `Shutdown` stops the hook before `on_app_exit()` and logs it.
- **Not a keylogger:** no key codes are stored, logged, or transmitted except aggregate counters (armed / suppressed / unarmed Volume-Up / LL-before-HID gap).
- **Antivirus false positives:** antivirus products may flag any `WH_KEYBOARD_LL` usage. While Skydive operation is not possible (control OFF, consent missing, receiver disconnected) or under `--self-check`, no hook is installed. The only occurrence of `SetWindowsHookExW` in the workspace is `crates/smb-app/src/volume_hook.rs`.
- **Known limitation:** a real Volume-Up key press inside the same 120 ms window as an armed DJI press could also be suppressed (the settings footnote and docs say so). The gate consumes one pulse only. Ordering between the HID read and the low-level hook is observed (50 ms proximity) but never delayed or blocked.

## 6. What the tool *does* write (complete list)

Being precise about writes avoids the impression of "no side effects at all":

| Write | Location | When |
| --- | --- | --- |
| Config JSON (atomic temp file + rename) | `%LOCALAPPDATA%\SkydiveMicBridge\config.json` | On settings changes; tests use temp dirs |
| Diagnostics report | User-selected path or `%LOCALAPPDATA%\SkydiveMicBridge\diagnostics\` | Only when the user clicks export / runs `export-report` |
| Autostart registry value | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` | Only when the user explicitly toggles autostart ON (initial OFF; removed on OFF) |
| Target application actions | Skydive UI / input | Only when the user enables Live mode, switches a TX to Skydive, and a verified button press occurs: UIA invoke/toggle for listening start/stop and stop-task; optionally `SendInput` for the launch shortcut (default `Ctrl+Shift+Space`, changeable or removable by the user) |
| Nothing on the DJI receiver or transmitter | — | No setting, firmware, storage, or clock writes are representable |

## 7. Verifying that no write path exists

Run these from the repository root in PowerShell. Expected results are shown; all were run during the pre-release audit (results in [COMPATIBILITY.md](COMPATIBILITY.md)).

```powershell
$src = Get-ChildItem crates -Recurse -File -Include *.rs

# 1. Only two allowlisted commands exist, and only one frame builder.
Select-String -Path crates\smb-core\src\safety.rs -Pattern 'pub enum AllowedReadOnlyCommand'
Select-String -Path $src.FullName -Pattern 'fn build_[a-z0-9_]+'
# -> build_get_version_v2 only

# 2. Driver installation / replacement APIs: expect no matches.
$src | Select-String -Pattern 'SetupDiCallClassInstaller|UpdateDriverForPlugAndPlayDevices|DiInstallDevice|DiInstallDriver|InstallHinfSection|pnputil|devcon|SetupCopyOEMInf|CM_Reenumerate'

# 3. Windows default-microphone / audio policy changes: expect no matches.
$src | Select-String -Pattern 'SetDefaultEndpoint|IPolicyConfig|SetDefault|ActivateAudioInterface'

# 4. Process injection / spawning: expect only CreateProcess absence; SetWindowsHookExW only in volume_hook.rs.
$src | Select-String -Pattern 'Command::new|CreateProcess|ShellExecute|OpenProcess|WriteProcessMemory|CreateRemoteThread|SetWindowsHookExW'

# 5. Raw device writes: WinUsb_WritePipe exists only in smb-dji\src\bulk.rs, and is reachable only via
#    ReceiverAdapter::transmit / send_allowlisted with an AllowlistedCommandFrame.
$src | Select-String -Pattern 'WinUsb_WritePipe|HidD_SetFeature|HidD_SetOutputReport|DeviceIoControl|WritePipe'

# 6. GPL reference: expect no matches in crates/.
$src | Select-String -Pattern 'lavdeck|piedol|GPL-3|GNU General Public'
```

Supporting automated tests:

- `smb-core` tests assert every forbidden pair and unknown pairs are rejected and that passive frames cannot be constructed.
- `smb-dji` unit tests assert the DUML frame builder only produces `(0x00, 0x01)` Get version frames and that no other command constructor exists.
- `smb-app` tests assert `--self-check`/mock path has no volume gate or hook, that smart-press toggles persist without a hook, and that a legacy `suppress_dji_volume_up = false` is forced to `true` (automatic) on load and reload.
- `smb-app` integration tests run only against temp config paths and mock backends; they never touch the real registry, PnP, or audio stacks.

Static checks are evidence about this source tree, not a proof of runtime behaviour on every machine. For runtime evidence in this release, see [COMPATIBILITY.md](COMPATIBILITY.md), which separates real-device verification from mock-only coverage.

## 8. Limitations of the safety claims

- The software cannot guarantee that Skydive's UI will not change or that UI Automation will always identify its controls; when identification is ambiguous, the controller returns `Unknown` and performs no action rather than clicking blindly.
- `WH_KEYBOARD_LL` behaviour can be influenced by other software on the machine (other hooks, security tools, accessibility tools).
- The "no hardware writes" claim is about the code in this repository. Third-party tools you run yourself (e.g. Zadig for an optional WinUSB binding) are outside this project's control.
- The real-device verification in this release is partial; see the honest matrix in [COMPATIBILITY.md](COMPATIBILITY.md).
