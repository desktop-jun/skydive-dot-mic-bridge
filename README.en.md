# Skydive + Dot Mic Bridge

[日本語](README.md) · v2.0.0 · Windows 11 x64 · [MIT](LICENSE)

[Downloads and removal](DOWNLOAD.md) · [Code signing policy](CODE_SIGNING.md) · [Privacy policy](PRIVACY.md)

Use the **lower button** on a DJI wireless mic to start and stop voice input in Skydive for Windows and in Dot, inside the ChatGPT desktop app. If Skydive is working on a task, the same button stops the task.

Plug in the receiver you already use via USB. There is no Bluetooth pairing with Windows and no extra driver. The upper button, onboard recording and everyday use as a microphone stay as they are.

This app was previously called Skydive Mic Bridge. If you use v1.x, read [Moving from v1.x](#moving-from-v1x) first.

[Getting started](#getting-started) · [Three modes](#three-modes) · [Supported receivers](#supported-receivers) · [Safety and privacy](#safety-and-privacy) · [Hardware testing](#hardware-testing)

## Getting started

**v2.0.0 is unsigned.** Compare its SHA-256 hash as shown in step 1 before you run it.

1. Download `skydive-dot-mic-bridge.exe` from **[Releases](https://github.com/desktop-jun/skydive-dot-mic-bridge/releases/latest)**. This single file is all you need to run.

   <details>
   <summary>Verify the download before running (SHA-256)</summary>

   Open PowerShell in the download folder and run:

   ```powershell
   (Get-FileHash -LiteralPath .\skydive-dot-mic-bridge.exe -Algorithm SHA256).Hash
   ```

   Compare the output with the `skydive-dot-mic-bridge.exe` entry in `SHA256SUMS.txt` from the same release (case-insensitive). Do not run the file if the hashes differ.

   </details>

2. Connect one DJI receiver to the PC via USB.
3. Start `skydive-dot-mic-bridge.exe`. It runs in the system tray. **The lower button works from the start.**
4. Get the app you want to control ready.
   - **Skydive:** If Home shows **Connect to Skydive…**, select it and choose Yes in the Windows prompt. If Skydive isn't running, it is opened without starting to listen. The connection ends when you quit this app, so select it again the next time you start the app.
   - **Dot:** Keep the ChatGPT desktop app open. You don't need **Connect to Skydive…**.
5. **Select the DJI receiver as your microphone input.** This app never changes your default Windows microphone. To speak through your DJI mic, set the receiver (for example, `Wireless Mic Rx`) as the input device in one of these ways:
   - **For all of Windows:** In **Settings › System › Sound**, select the receiver under **Input**. It becomes your default microphone.
   - **For Skydive or ChatGPT only (your usual default microphone stays the same):** Start the app you want to use, open **Settings › System › Sound › Volume mixer**, and set that app's **Input device** to the receiver. If the app isn't listed, start voice input once and check again.

Setup is done. You can close the window and leave the app in the tray.

## Three modes

Choose what the lower button controls under **Controls** in Settings.

| Mode | What the lower button does |
| --- | --- |
| **Two-beat picker** (default) | Press once and Skydive and Dot light up in turn. Press again while the one you want is lit to start it, or wait and the picker closes without starting anything. |
| **Skydive only** | Press to start listening, press again to stop. |
| **Dot only** | Press to start dictation, press again to transcribe and send. Skydive is never controlled. |

You can also change the picker's order and how long each option stays lit.

**With Skydive**

- A press while Skydive is listening or working stops it right away, without the picker. Stopping tasks can be turned off in Settings.
- If Skydive isn't on screen, the app calls it up with the launch shortcut (default `Ctrl+Shift+Space`).
- If Skydive isn't running at all, the app opens it once and then starts listening. This takes a few seconds. If you cleared the launch shortcut (×), nothing is opened.
- Listening that this app started stops by itself after 10 minutes. You can change the time or turn this off.

**With Dot**

- The app brings ChatGPT to the front, switches to Dot even if another chat is open, and starts dictation. If it can't confirm that Dot is on screen, it doesn't start recording.
- Press again when you finish to transcribe and send. You can choose to leave the text in the message box instead.
- Pressed by mistake? Press again within 1.5 seconds of the start to cancel without sending. You can set this from 0 to 5 seconds.
- Dictation stops by itself after 5 minutes, without sending. You can set this from 1 to 60 minutes.
- ChatGPT can be in English or Japanese.

**On-screen prompt**

- A small prompt shows the picker and the state of Dot. It is not shown once you pick Skydive, or in Skydive only.
- There are three styles: **Icons only (horizontal)**, the default, **Icons only (vertical)** and **Names (horizontal)**. The style with names also lets you choose the colors.
- Select **Adjust position**, then drag to move the prompt or scroll to resize it (70–200% in 5% steps). It snaps to screen edges and centers, and its place and size are saved automatically.
- At all other times, clicks and scrolling pass through it.

**Turning it off for a while** · Turn off **Use the lower button** in Settings or in the tray menu. While it is off, the button's own volume-up works as usual. The switch is saved for the USB port the receiver is plugged into, so it starts on again in another port.

**Display language** · The app is in Japanese if your Windows display language is Japanese, and in English otherwise. You can also set it under **Language** in Settings.

## Moving from v1.x

1. In the old Skydive Mic Bridge (`smb-app.exe`), turn off **Start at sign-in**, then select **Safe exit**.
2. Follow [Getting started](#getting-started) to run `skydive-dot-mic-bridge.exe`.

**Don't run the old and new apps at the same time.** Both would react to the lower button.

Settings from v1.x are not carried over. The **Begin authorization…** step from v1.x is gone. If you no longer need the old settings, quit the old app and delete the `%LOCALAPPDATA%\SkydiveMicBridge` folder.

## Supported receivers

| DJI Mic Mini 2S | USB ID | Lower-button single-press detection |
| --- | --- | --- |
| **Standard Receiver** | `2CA3:4015` | Verified on hardware |
| **Mobile Receiver** | `2CA3:4011` | Verified on hardware |

Other DJI USB receivers are designed to work if they use VID `2CA3` and expose Consumer Control Volume Increment (`0x00E9`), but none have been tested on hardware. While two or more receivers are connected, a press does nothing, because the app can't tell them apart.

Button detection uses the standard Windows HID driver. WinUSB is not needed.

Rapid double presses and long presses are not supported because the hardware does not send distinct signals for them. The second press of the two-beat picker is an ordinary single press, made after you see the lights.

## Safety and privacy

- **DJI hardware is only read** — Firmware, device settings and onboard storage are never touched. The upper button (power and onboard recording) and ordinary microphone use such as calls and recording keep working.
- **Windows settings stay as they are** — Drivers, audio settings and the default microphone are never changed. You choose the microphone input yourself in step 5 of [Getting started](#getting-started).
- **Automatic volume-up blocking** — Each press of the lower button also sends a volume-up signal. While the button is in use, the app blocks that signal automatically. There is nothing to set up, and keyboard volume keys keep working.
- **No action without confirmation** — If the state of Skydive or ChatGPT can't be confirmed, nothing is started or sent.
- **Local only** — This app itself makes no network requests and records no audio. Skydive and ChatGPT do the recording and transcription.

<details>
<summary>Scope of administrator rights</summary>

The app runs with standard user rights. Skydive runs as administrator, so when you select **Connect to Skydive…**, the app starts the same `skydive-dot-mic-bridge.exe` as an elevated helper (`--skydive-helper`) that only controls Skydive. Windows asks for approval each time you connect.

The helper checks Skydive's state and presses its buttons. It has no window, does not access HID devices and does not load settings. It ends when you quit the app. Dot is controlled without administrator rights.

[Safety design details](docs/SAFETY.md)

</details>

## Hardware testing

These were verified on hardware in December 2026 with Windows 11 and a DJI Mic Mini 2S.

| Area | What was verified |
| --- | --- |
| Lower-button single press | Both the Standard and the Mobile Receiver |
| Starting and stopping Skydive | Starting and stopping with single presses, and starting from the two-beat picker |
| Stopping a Skydive task | Right after a task starts and while it runs (Mobile Receiver, v1.0.0) |
| Opening Skydive | On a press while it isn't running, and right after **Connect to Skydive…** |
| Dot | Picking Dot in the two-beat picker, switching to it automatically, dictating and sending |
| Lower-button control and automatic volume-up blocking in the final v2.0.0 development build | Standard Receiver |

The checks of features new in v2.0.0 were made on development builds before release. **The released `skydive-dot-mic-bridge.exe`, with its new name and icons, has not been run on hardware yet.** Its control code is the same as in the final development build, and it passes 724 automated tests.

<details>
<summary>Other items not verified on hardware</summary>

- Canceling Dot, leaving the text in the message box without sending, and ChatGPT in English
- **Skydive only** and **Dot only** as separate checks
- Changing the input device for ChatGPT alone in the volume mixer
- DJI receivers other than the two above, and two transmitters (TX) at once
- Stopping a Skydive task with the Standard Receiver
- Tray icon blinking, notifications and starting with Windows

</details>

[Full compatibility and verification matrix](docs/COMPATIBILITY.md)

## Developer resources

[Changelog](CHANGELOG.md) · [Security policy](SECURITY.md)

<details>
<summary>Build, diagnostics, and WinUSB</summary>

- For building from source and contributing, see [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
- `smb-diag.exe` and `smb-skydive-helper.exe` are optional tools for diagnostics and development.
- If you bound WinUSB manually in the past and want to go back to the original state, follow the [restore steps](docs/SAFETY.md#six-step-restore).

</details>

## License

Skydive + Dot Mic Bridge is an independent open-source project under the [MIT License](LICENSE). It is not affiliated with DJI or OpenAI. The two icons in the on-screen prompt are original artwork made for this project. No official OpenAI assets are included.

The GPL-3.0 project `piedol/lavdeck` was not referenced or used.

[Third-party notices](THIRD_PARTY_NOTICES.md)
