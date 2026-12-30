# Changelog

## [2.0.0] - 2026-12-31

Skydive Mic Bridge is now **Skydive + Dot Mic Bridge**. The lower button controls Dot dictation in the ChatGPT desktop app as well as Skydive.

### Before you update

- The executable is now `skydive-dot-mic-bridge.exe` (was `smb-app.exe`), and settings are stored in `%LOCALAPPDATA%\SkydiveDotMicBridge`. Settings from v1.x are not carried over.
- Turn off **Start at sign-in** in the v1.x app and quit it before you start v2.0.0. The two apps don't block each other, and both would react to the lower button.

### Added

- Dot dictation. A press brings ChatGPT to the front, switches to Dot even if another chat is open, and starts dictation. The next press transcribes and sends. The text can be left in the message box instead, a press right after the start cancels without sending (1.5 seconds by default, adjustable from 0 to 5), and dictation stops without sending after 5 minutes (adjustable from 1 to 60). Works with ChatGPT in Japanese and English. Nothing is recorded unless Dot's own screen is confirmed.
- Three modes for the lower button: the two-beat picker (default), **Skydive only** and **Dot only**. In the picker, Skydive and Dot light up in turn and a second press takes the one that is lit. Its order and beat length are adjustable.
- An on-screen prompt for the picker and Dot, with three styles: icons only (horizontal, the default), icons only (vertical) and names (horizontal). It can be dragged, resized with the wheel (70–200% in 5% steps) and snaps to screen edges and centers. Outside of adjusting, clicks pass through it and it never takes focus.
- Original icons for Skydive and Dot, drawn for this project and released under the MIT License. No official OpenAI assets are included.
- A language setting: automatic, Japanese or English.
- When Skydive isn't running at all (no `Skydive.exe` process), pressing the lower button opens the Skydive app once, the same way its Start menu entry does, and then starts voice input. While Skydive waits in the background, the launch shortcut is sent as before. Nothing is opened in dry run or with the launch shortcut cleared.
- When **Connect to Skydive…** succeeds and no `Skydive.exe` process exists, Skydive is opened right then, without starting voice input, so the first press doesn't wait for it. Once Skydive is seen, the dashboard comes back to the front if it is showing. Nothing is opened in dry run, in **Dot only**, or while Skydive is already running.

### Changed

- The lower button works from the start. The permission step (**Begin authorization…** and a press within 60 seconds) is gone. **Use the lower button** in Settings or the tray menu turns it off for a while.
- The Home screen now shows one status card and four connection rows, and fits without scrolling. Help texts are shorter, and line breaks were revised in both languages.
- The app reads the receiver through Windows HID only. It no longer opens the optional WinUSB interface. `smb-diag` still can.
- **Start at sign-in** is now called **Start with Windows**, and **Safe exit** is now called **Quit** in the English interface.

### Fixed

- The volume could still go up when Windows delivered the lower button's volume-up key before its HID report. The keyboard hook now waits up to 35 ms for the report before it lets a volume-up key through. A Volume Up key on a keyboard can therefore act up to 35 ms later while the lower button is in use.
- A Skydive composer button is used as a stop button only if it also carries one of the known stop names. Otherwise the state is treated as unknown and nothing is pressed.

The Dot flow, the picker, opening Skydive and the volume-up fix were verified on hardware with development builds. The released executable itself has not been run on hardware yet. See the [compatibility and hardware verification matrix](docs/COMPATIBILITY.md).

## [1.1.0] - 2026-12-29

- Select Japanese or English at startup from the Windows display language. The app defaults to English for other languages.
- Localize the dashboard, settings, diagnostics, tray menu, alerts and help. Both languages are embedded in the same executable. Microphone names, shortcuts, permissions and device access are unchanged.

## [1.0.0] - 2026-12-29

First stable release of Skydive Mic Bridge for Windows 11.

- Control Skydive voice input from the lower button of a DJI Mic receiver. Permission is saved locally for that receiver. The press that grants permission performs no Skydive action.
- Read DJI Consumer Control Volume Increment (`0x00E9`) through Windows HID. Mic Mini 2S Standard (`2CA3:4015`) and Mobile (`2CA3:4011`) operation was confirmed on pre-release builds. Other DJI USB receivers with the same HID usage are eligible after a physical permission press.
- Stop an active task using the Skydive pill's usable Stop button, even before its title appears. The composer can stop work while the pill's Stop is still being rendered, including when both Stop and Mic are ready in the composer.
- Run from a single tray executable with an on-demand embedded helper for Skydive. Hardware and audio settings stay under the user's control.

On 2026-12-29, hardware tests with the Mic Mini 2S Mobile Receiver (`2CA3:4011`) confirmed that the v1.0.0 HID parser handled lower-button presses to start and stop voice input and to stop tasks from both the work pill and the composer. End-to-end checks with this parser are still pending for the Standard Receiver (`2CA3:4015`) and other compatible models. See the [compatibility and hardware verification matrix](docs/COMPATIBILITY.md).

[2.0.0]: https://github.com/desktop-jun/skydive-dot-mic-bridge/compare/v1.1.0...v2.0.0
[1.1.0]: https://github.com/desktop-jun/skydive-dot-mic-bridge/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/desktop-jun/skydive-dot-mic-bridge/releases/tag/v1.0.0
