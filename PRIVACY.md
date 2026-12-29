# Privacy policy · Skydive Mic Bridge

**The bridge runs locally.** It has no network client, analytics service or automatic updater. It does not record, transcribe or upload microphone audio. Skydive handles voice input when you ask the bridge to start it.

## What the bridge processes

- **Device and app state.** The bridge reads button events and receiver identifiers. It checks the state of Skydive through Windows APIs to choose the appropriate action. When you select **Skydive に接続…**, Windows asks for permission to run a local helper for these controls.
- **Volume keys.** The microphone button also sends a Volume Up event. While button control is active, a Windows keyboard hook checks for that event and passes other keys through. It does not save typed text. A physical Volume Up press during the same brief interval can also be suppressed. See the [safety notes](docs/SAFETY.md).
- **Local files.** Settings and receiver permissions are saved under `%LOCALAPPDATA%\SkydiveMicBridge` in `config.json`. WebView2 uses a separate `WebView2` subfolder. Enabling **ログイン時に自動起動** creates a startup entry for your Windows account. Disabling it removes the entry.
- **Diagnostics.** Reports are exported locally on request. They can contain hardware details and application state. Inspect reports and remove identifiers before sharing them. The bridge does not submit them automatically.

## Other software

Skydive and the Microsoft Edge WebView2 Runtime are separate applications or components. The bridge's local processing does not imply that those products work offline. Review the [OpenAI Privacy Policy](https://openai.com/policies/privacy-policy/), [WebView2 diagnostic data documentation](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy) and [Microsoft Privacy Statement](https://www.microsoft.com/en-us/privacy/privacystatement).

## Removing your data

Use **許可を取り消す** to revoke receiver permission. To clear saved data, follow the [removal instructions](DOWNLOAD.md#removal). Delete any separately exported reports from the locations you chose.

## 日本語

このアプリはマイクのボタン操作、レシーバーの識別情報、Skydive の状態を PC 内で処理します。音声の録音・文字起こし・アップロードは行いません。音声入力は Skydive が担当します。音量アップの誤操作を防ぐためにキーイベントを確認しますが、入力した文章は保存しません。

設定やレシーバーの許可情報、WebView2 のデータは PC 内に保存されます。診断レポートは利用者の操作で書き出され、自動送信されません。共有する場合は機器の識別情報などを確認してください。Skydive と WebView2 の通信や診断データには、それぞれの提供元の方針が適用されます。

[データの削除方法](DOWNLOAD.md#removal) · [セキュリティ上の問題の連絡先](SECURITY.md#how-to-report-a-vulnerability-or-hardware-safety-issue)
