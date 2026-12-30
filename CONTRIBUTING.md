# Contributing

Thank you for considering a contribution! This project has a strict safety contract, so please read the rules below before opening a pull request.

## Development setup

- Windows 11 x64 (tests and the app crate `smb-app` target Windows; `smb-core` and DUML parsing are OS-independent).
- Rust 1.100 (2021 edition).
- Build and verify locally:

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace

# GUI-subsystem binary: judge by exit code (0 = pass). No stdout.
$p = Start-Process -FilePath .\target\release\skydive-dot-mic-bridge.exe -ArgumentList "--self-check" -Wait -PassThru
$p.ExitCode
```

CI runs the same checks on `windows-latest`; see [.github/workflows/ci.yml](.github/workflows/ci.yml).

## Safety rules (non-negotiable)

1. **No new hardware write paths.**
   - Do not add setting-write, clock-sync (`0x0033`), storage-format (`0x0007`), recording, mute, gain, or firmware/DFU commands.
   - Do not add a raw-byte send API. All transmissions must go through `AllowlistedCommandFrame`.
   - Adding a new `AllowedReadOnlyCommand` requires a documented read-only proof, unit tests showing every other command is still forbidden, and explicit maintainer review. In general, new allowlist entries should be rejected.
2. **No automatic driver changes.** Never call driver install/replace/bind APIs. The app may only report that WinUSB is unbound and must leave the decision to the user.
3. **No Windows audio/default-mic changes.** Do not use policy-config or default-endpoint APIs. Audio enumeration must stay read-only.
4. **No process injection, private APIs, or fixed-coordinate clicks.** Skydive is driven only via documented UI Automation, the user-configured launch shortcut and the shell activation of its app entry. Dot is driven only via UI Automation inside the verified ChatGPT window and ChatGPT's own `Ctrl+.` shortcut. Nothing may be dictated or sent unless Dot's own screen was read back, and a disconnect, time limit, sleep, control OFF or exit must stop without sending.
5. **Fail closed.** When attribution is `Ambiguous`, the target state is `Unknown`, or a capability is not `Verified`, do nothing. Never add "best effort" guessing. Manual bindings must be revoked on reconnect, second RX, disconnect, sleep resume, topology change, and exit.
6. **Never map the upper button or long press to an AI action.**
7. **Keyboard hook hygiene.** The hook must stay automatic (no user setting), only handle `VK_VOLUME_UP`, and pass every other key on at once. Its callback may wait for the matching HID report for at most `DEFAULT_LL_WAIT_FOR_HID_MS` (35 ms); do not add any other wait. It must be installed only on the live path while the lower button is in effect (exactly one receiver connected and control ON), and always be removed on control OFF, receiver disconnect or exit. Mock and `--self-check` paths must have no gate/hook.
8. **Honesty in docs and UI.** Do not describe unverified features as verified. Update [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) when adding or changing evidence, and keep "実機確認済み" separate from "モック自動テスト済み".
9. **Licences.** Do not reference, copy, or fetch GPL-licensed code (including `piedol/lavdeck`). Only permissively licensed references (see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)) may be used, and new dependencies must use an OSI-approved permissive licence compatible with MIT.

## Tests

- Unit and integration tests must use mock adapters, mock UIA, a mock Dot window, mock shortcut senders, mock autostart, and temporary directories. They must **never** touch the real registry, the real `%LOCALAPPDATA%` config, PnP state, drivers, audio settings, or real hardware.
- Tests must not send keyboard input or change Windows volume.
- `cargo test --workspace` must pass without hardware attached.
- `skydive-dot-mic-bridge.exe --self-check` must exit 0 with no side effects on `HKCU\...\Run`, PnP state, or audio configuration.
- Add tests for every behaviour change, especially negative/fail-closed cases.

## Code style

- Run `cargo fmt --all` before committing.
- `cargo clippy --workspace --all-targets -- -D warnings` must be clean.
- Public items in crates with `#![warn(missing_docs)]` need doc comments.
- Keep `smb-core` OS-independent and pure; put Windows API usage behind `#[cfg(windows)]` in `smb-dji`, `smb-skydive`, or `smb-app`.

## Documentation

- User-facing changes should update `README.md` and `README.en.md`. The ChatGPT feature is written "Dot", never in capitals; a test checks the code and both files.
- User-facing text in the app exists in Japanese and English: `tr!` / `trf!` in Rust and the `TEXT` table in `crates/smb-app/assets/app.js`.
- Architecture/safety changes should update `docs/ARCHITECTURE.md` and/or `docs/SAFETY.md`.
- Record verification evidence honestly in `docs/COMPATIBILITY.md` (state what was actually tested, on which hardware, and what remains unverified).
- Add notable changes to [CHANGELOG.md](CHANGELOG.md).

## Preparing a release

- Follow the [Code signing policy](CODE_SIGNING.md). Review changes to dependencies, build scripts and workflows as part of the release.
- Update [Downloads](DOWNLOAD.md) with the tag, build record, checksum file and actual signing status. Include the [Code signing policy](CODE_SIGNING.md) and [Privacy policy](PRIVACY.md) links in the release notes. Keep the unsigned notice on any release that shipped unsigned.

## Filing bugs with diagnostics

1. Run the read-only diagnostics:
   ```powershell
   .\target\release\smb-diag.exe probe
   .\target\release\smb-diag.exe probe-skydive
   ```
2. Export an anonymised report:
   ```powershell
   .\target\release\smb-diag.exe export-report --out .\report.json
   ```
   The report masks 14-character serial strings and contains no audio data.
3. Open an issue and attach `report.json` plus:
   - Windows version, and whether the DJI receiver is the standard RX (`2CA3:4015` / `4115`) or mobile RX (`2CA3:4011`);
   - which mode you use (two-beat picker, Skydive only, Dot only) and, for Dot, the language of ChatGPT;
   - the exact steps to reproduce and what you expected vs. observed.
4. For security or hardware-safety problems, follow [SECURITY.md](SECURITY.md) instead of opening a public issue.

## Pull requests

- Keep changes focused and describe the safety impact (or state "no safety impact").
- Mention which checks you ran and their results.
- By contributing, you agree that your contributions are licensed under the MIT License.
