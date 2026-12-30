# Code signing policy

**Skydive + Dot Mic Bridge v2.0.0 is unsigned**, and so were v1.1.0 and v1.0.0 (Skydive Mic Bridge). Before running `skydive-dot-mic-bridge.exe`, follow the [download verification steps](DOWNLOAD.md#before-running) to compare its SHA-256 hash with the entry in `SHA256SUMS.txt` from the same release. If the values differ, do not run the file. A matching hash does not verify the publisher’s identity.

**v2.0.0 は未署名です。** 以前の v1.1.0 と v1.0.0（Skydive Mic Bridge）も未署名です。起動前に、[ダウンロードページの手順](DOWNLOAD.md#before-running)に沿って、`skydive-dot-mic-bridge.exe` の SHA-256 ハッシュを同じリリースの `SHA256SUMS.txt` にある値と照合してください。一致しない場合は起動しないでください。ハッシュが一致しても、発行元の身元までは確認できません。

## Release checks

[desktop-jun](https://github.com/desktop-jun) maintains this [MIT-licensed project](LICENSE) and reviews contributions, including changes to dependencies and build scripts.

- Use multi-factor authentication for GitHub.
- Check the release tag, source commit and results of the [release workflow](.github/workflows/ci.yml) before publishing.
- Generate `SHA256SUMS.txt` from the final release files and publish it with those files.
- State the signing status of each release in its release notes and on the [downloads page](DOWNLOAD.md).

## Privacy policy

The bridge processes button events locally and does not send data over the network. See the [privacy policy](PRIVACY.md) for local settings, diagnostics and the separate behavior of Skydive, ChatGPT and WebView2. Please report suspected tampering through the [security reporting process](SECURITY.md#how-to-report-a-vulnerability-or-hardware-safety-issue).
