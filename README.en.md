# Skydive Mic Bridge

[日本語](README.md) · v1.1.0 · Windows 11 x64 · [MIT](LICENSE)

[Downloads and removal](DOWNLOAD.md) · [Code signing policy](CODE_SIGNING.md) · [Privacy policy](PRIVACY.md)

Press the **lower link button** on a DJI Mic Mini 2S once to start voice input in Skydive for Windows. Press it again to stop listening. If Skydive is working on a task, press the same button once to stop the task.

**Supports both the Standard Receiver and the Mobile Receiver.** Just plug in the receiver you already use via USB — no Bluetooth pairing with Windows and no extra drivers needed (zero-driver single-press detection verified on real hardware for both receivers).

[Getting started](#getting-started) · [Supported receivers](#supported-receivers) · [Safety and privacy](#safety-and-privacy) · [Hardware testing](#hardware-testing)

## Getting started

**v1.1.0 is unsigned.** Before running `smb-app.exe`, follow the steps below to compare its SHA-256 hash with the value in `SHA256SUMS.txt`.

Skydive Mic Bridge runs in the Windows system tray.

**Display language** · The app starts in Japanese if your Windows display language is Japanese. Otherwise it starts in English. After changing your display language, sign out of Windows if prompted and relaunch the app. Keyboard layout and regional formats do not affect the interface.

1. Download `smb-app.exe` from **[Releases](https://github.com/desktop-jun/skydive-mic-bridge/releases/latest)**. This single file is all you need to run.

   <details>
   <summary>Verify the download before running (SHA-256)</summary>

   `smb-app.exe` is not code-signed. Open PowerShell in the download folder and run:

   ```powershell
   (Get-FileHash -LiteralPath .\smb-app.exe -Algorithm SHA256).Hash
   ```

   Compare the output against the `smb-app.exe` entry in `SHA256SUMS.txt` from the same release (case-insensitive). Do not run the file if the hashes do not match.

   </details>

2. Connect your receiver to the PC via USB.
3. Start Skydive Mic Bridge (`smb-app.exe`). **You can set up the bridge without starting Skydive first.**
4. If you see **Connect to Skydive…** (Skydive に接続…), click it and approve the Windows prompt.
5. Click **Begin authorization…** (許可を始める…), then press the mic's lower button once within 60 seconds. This first press only grants permission. It does not start voice input.
6. **Select the DJI receiver as your microphone input.** The app never changes your default Windows microphone automatically. To use your DJI mic for voice input, set the receiver (for example, `Wireless Mic Rx`) as the input device in one of these ways:
   - **For all of Windows:** In **Settings › System › Sound**, select the receiver under **Input**. It becomes your default microphone.
   - **For Skydive only (your usual default microphone stays the same):** Start Skydive, open **Settings › System › Sound › Volume mixer**, and set Skydive's **Input device** to the receiver. If Skydive isn't listed, start voice input once and check again.

**After setup**

If the Skydive launch shortcut (default `Ctrl+Shift+Space`) works on your PC, you can leave the Skydive window closed. Press the lower button once to bring up Skydive and start voice input. Press it again to stop listening. If Skydive is working on a task, press the same button once to stop the task.

- If the shortcut doesn't bring up Skydive, start Skydive manually.
- To revoke permission for this receiver, click **Revoke access** (許可を取り消す).

![Skydive Mic Bridge home screen preview (light mode)](docs/images/home-light.png)

*Preview rendered with mock data.*

## Supported receivers

| DJI Mic Mini 2S | USB ID | Lower-button single-press detection |
| --- | --- | --- |
| **Standard Receiver** | `2CA3:4015` | Verified on hardware |
| **Mobile Receiver** | `2CA3:4011` | Verified on hardware |

Other DJI Mic USB receivers are compatible if they use DJI's USB VID `2CA3` and expose Consumer Control Volume Increment (`0x00E9`). Connect one receiver and grant permission with a physical button press. Hardware verification covers the two Mic Mini 2S receivers listed above.

Button detection uses the standard Windows HID driver. Bulk communication via WinUSB (`MI_04` on Standard RX, `MI_06` on Mobile RX) is not needed for normal operation and has not been verified on hardware.

Rapid double presses and long presses are not supported because the hardware does not emit distinct HID reports for them.

## Safety and privacy

- **On-device recording and native controls stay untouched** — Access to DJI hardware is strictly read-only. Firmware, device settings, and onboard storage are never touched, so the upper button (power / onboard recording) and PC audio recording continue to work as usual.
- **Volume and audio untouched** — While Skydive control is active, volume-up from the DJI lower button is suppressed automatically with no configuration required, while regular keyboard volume keys continue to work normally. Windows audio settings and the default microphone are never changed automatically. You choose the microphone input yourself in step 6 of [Getting started](#getting-started).
- **Fail-closed operation** — Whenever Skydive's state cannot be verified, no action is sent.
- **Local and private** — Skydive Mic Bridge makes no network requests and never logs or forwards window titles.

<details>
<summary>Scope of administrator elevation</summary>

The app normally runs with standard user privileges. Only on initial connection does it launch the same `smb-app.exe` elevated in a minimal helper mode (`--skydive-helper`) dedicated to talking to Skydive over a local named pipe.

In this mode, WebView2 is never started, HID devices are not opened, and settings files are not loaded.

[Safety design details](docs/SAFETY.md)

</details>

## Hardware testing

The hardware results below come from earlier builds. [Windows CI](https://github.com/desktop-jun/skydive-mic-bridge/actions/runs/52529213563) checked both languages with simulated receiver data and ran the standalone EXE self-check. We have yet to test v1.1.0 with a physical receiver.

| Area | Verified on hardware | Pending in those tests |
| --- | --- | --- |
| Start and stop voice input | Lower-button presses on the Mobile Receiver in v1.0.0 and on the Standard Receiver in a pre-release build | Standard Receiver in v1.0.0 |
| Stop a task | With the Mobile Receiver in v1.0.0, one press stopped a task at launch (composer) or while running (status pill) | Task stopping on the Standard Receiver and in alternate composer layouts |
| Volume suppression | Suppressing Volume-Up from the lower button | New automatic-only suppression policy |

The read-only self-check (`--self-check`) has also been verified on hardware.

<details>
<summary>Other unverified items</summary>

- Sending the Skydive launch shortcut
- Two transmitters (TX) connected simultaneously
- Tray icon blink, balloon notifications, and WebView2 release while hidden

</details>

[Full compatibility and verification matrix](docs/COMPATIBILITY.md)

## Developer resources

[Changelog](CHANGELOG.md) · [Security policy](SECURITY.md)

<details>
<summary>Build, diagnostics, and WinUSB</summary>

- For building from source and contributing, see [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
- `smb-diag.exe` and `smb-skydive-helper.exe` are optional tools for diagnostics and development.
- If you manually bound WinUSB and want to restore the default driver, check the target interface in [docs/PROTOCOL_NOTES.md](docs/PROTOCOL_NOTES.md).

</details>

## License

Skydive Mic Bridge is an independent open-source project under the [MIT License](LICENSE). It is not affiliated with DJI or OpenAI.

The GPL-3.0 project `piedol/lavdeck` was not referenced or used.

[Third-party notices](THIRD_PARTY_NOTICES.md)
