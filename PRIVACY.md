# Privacy policy · Skydive + Dot Mic Bridge

**The bridge runs locally.** It has no network client, analytics service or automatic updater. It does not record, transcribe or upload microphone audio. Skydive and the ChatGPT desktop app handle voice input when you ask the bridge to start it.

## What the bridge processes

- **Device and app state.** The bridge reads button events and receiver identifiers. It checks the state of Skydive through Windows APIs to choose the appropriate action. When you select **Connect to Skydive…**, Windows asks for permission to run a local helper for these controls.
- **ChatGPT window.** To control Dot, the bridge looks in the ChatGPT window for specific buttons and for the sidebar entry of Dot, by their names. It uses them to confirm that Dot is on screen and to start, finish, send or cancel dictation. It does not collect or save your chats or the transcribed text.
- **Volume keys.** The microphone button also sends a Volume Up event. While button control is active, a Windows keyboard hook checks for that event and passes other keys through. It does not save typed text. A Volume Up key on a keyboard can act up to 35 ms later during that time, and a press that coincides with the microphone button can also be suppressed. See the [safety notes](docs/SAFETY.md).
- **Local files.** Settings are saved in `config.json` under `%LOCALAPPDATA%\SkydiveDotMicBridge`, including the on/off switch of each receiver together with its Windows device ID. WebView2 uses a separate `WebView2` subfolder. Enabling **Start with Windows** creates a startup entry for your Windows account. Disabling it removes the entry.
- **Diagnostics.** Reports are exported locally on request. They can contain hardware details and application state. Inspect reports and remove identifiers before sharing them. The bridge does not submit them automatically.

## Other software

Skydive, the ChatGPT desktop app and the Microsoft Edge WebView2 Runtime are separate applications or components. The bridge's local processing does not imply that those products work offline. Your voice and the text made from it are handled by Skydive or ChatGPT under their own policies. Review the [OpenAI Privacy Policy](https://openai.com/policies/privacy-policy/), [WebView2 diagnostic data documentation](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy) and [Microsoft Privacy Statement](https://www.microsoft.com/en-us/privacy/privacystatement).

## Removing your data

To clear saved data, follow the [removal instructions](DOWNLOAD.md#removal). Data saved by v1.x stays in its own folder, `%LOCALAPPDATA%\SkydiveMicBridge`, until you delete it. Delete any separately exported reports from the locations you chose.

## 日本語

このアプリは、マイクのボタン操作、レシーバーの識別情報、Skydive と ChatGPT の画面の状態を PC 内で処理します。音声の録音・文字起こし・アップロードは行いません。音声入力は Skydive と ChatGPT が担当します。

Dot を操作するときは、ChatGPT の画面から決まった名前のボタンとサイドバーの項目だけを探し、Dot の画面の確認と、音声入力の開始・終了・送信・取り消しに使います。会話の内容や文字起こしの結果を集めたり保存したりすることはありません。

音量アップの誤操作を防ぐためにキーイベントを確認しますが、入力した文章は保存しません。下ボタンで操作できる間は、キーボードの音量アップの反応が最大 35 ミリ秒遅れることがあります。

設定（レシーバーごとのオン・オフと機器の識別子を含みます）と WebView2 のデータは、`%LOCALAPPDATA%\SkydiveDotMicBridge` に保存されます。診断レポートは利用者の操作で書き出され、自動送信されません。共有する場合は、機器の識別情報などを確認してください。Skydive、ChatGPT、WebView2 の通信や診断データには、それぞれの提供元の方針が適用されます。

[データの削除方法](DOWNLOAD.md#removal) · [セキュリティ上の問題の連絡先](SECURITY.md#how-to-report-a-vulnerability-or-hardware-safety-issue)
