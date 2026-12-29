# Changelog

## [1.1.0] - Unreleased

- Select Japanese or English at startup from the Windows display language. The app defaults to English for other languages.
- Localize the dashboard, settings, diagnostics, tray menu, alerts and help. Both languages are embedded in the same executable. Microphone names, shortcuts, permissions and device access are unchanged.

## [1.0.0] - 2026-12-29

First stable release of Skydive Mic Bridge for Windows 11.

- Control Skydive voice input from the lower button of a DJI Mic receiver. Permission is saved locally for that receiver. The press that grants permission performs no Skydive action.
- Read DJI Consumer Control Volume Increment (`0x00E9`) through Windows HID. Mic Mini 2S Standard (`2CA3:4015`) and Mobile (`2CA3:4011`) operation was confirmed on pre-release builds. Other DJI USB receivers with the same HID usage are eligible after a physical permission press.
- Stop an active task using the Skydive pill's usable Stop button, even before its title appears. The composer can stop work while the pill's Stop is still being rendered, including when both Stop and Mic are ready in the composer.
- Run from a single tray executable with an on-demand embedded helper for Skydive. Hardware and audio settings stay under the user's control.

On 2026-12-29, hardware tests with the Mic Mini 2S Mobile Receiver (`2CA3:4011`) confirmed that the v1.0.0 HID parser handled lower-button presses to start and stop voice input and to stop tasks from both the work pill and the composer. End-to-end checks with this parser are still pending for the Standard Receiver (`2CA3:4015`) and other compatible models. See the [compatibility and hardware verification matrix](docs/COMPATIBILITY.md).
