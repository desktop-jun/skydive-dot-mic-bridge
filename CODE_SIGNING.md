# Code signing policy

**Skydive Mic Bridge v1.0.0 is unsigned.** This project is seeking code signing through [SignPath Foundation](https://signpath.org/). The foundation has not signed this release. See [Downloads](DOWNLOAD.md) for the files, checksums and build record.

**v1.0.0 は未署名です。** 今後のリリースで SignPath Foundation によるコード署名の利用を希望しています。現行版の照合手順は[ダウンロードページ](DOWNLOAD.md)にあります。

## Responsibility

Skydive Mic Bridge is an independently maintained [MIT-licensed project](LICENSE). One maintainer holds all three roles.

| Role | Member | Responsibility |
| --- | --- | --- |
| Author / committer | [desktop-jun](https://github.com/desktop-jun) | Maintain the source, dependencies and build workflow. |
| Reviewer | [desktop-jun](https://github.com/desktop-jun) | Review changes from other contributors before merging, including changes to build scripts. |
| Signing approver | [desktop-jun](https://github.com/desktop-jun) | Check the release tag, source commit, build results and files, then manually approve each signing request. |

## Rules for signed releases

- Team members must use multi-factor authentication for GitHub and SignPath.
- Only submit project executables built from this [public repository](https://github.com/desktop-jun/skydive-mic-bridge) on GitHub-hosted runners. Use the artifacts from the [release workflow](.github/workflows/ci.yml). Keep third-party installers and prebuilt tools out of the signing request.
- Require the product name `Skydive Mic Bridge` and a consistent product version on all binaries in the request. Enforce those restrictions in SignPath before signing.
- Verify the returned signatures and calculate the published SHA-256 checksums from the final files. Identify which files are signed in the release notes.

If the project is accepted, releases signed through the program will carry this credit:

> Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org/)

The certificate would identify SignPath Foundation as the publisher. The foundation may revoke it under its [Code of Conduct](https://signpath.org/terms).

## Privacy policy

The bridge processes button events locally and does not send data over the network. See the [privacy policy](PRIVACY.md) for local settings, diagnostics and the separate behavior of Skydive and WebView2. Please report suspected tampering through the [security reporting process](SECURITY.md#how-to-report-a-vulnerability-or-hardware-safety-issue).
