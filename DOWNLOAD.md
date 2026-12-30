# Skydive + Dot Mic Bridge · Downloads

Use the lower button on a DJI wireless microphone to control voice input in Skydive and in Dot (ChatGPT desktop app) on Windows 11 x64. To use the app, download **skydive-dot-mic-bridge.exe**. The two additional executables in the release are developer tools.

DJI ワイヤレスマイクの下ボタンで、Windows 版 Skydive と、ChatGPT デスクトップアプリの Dot の音声入力を操作できます。通常の利用に必要な実行ファイルは **skydive-dot-mic-bridge.exe** だけです。

## v2.0.0 · Windows 11 x64

[Download skydive-dot-mic-bridge.exe](https://github.com/desktop-jun/skydive-dot-mic-bridge/releases/download/v2.0.0/skydive-dot-mic-bridge.exe) · [SHA256SUMS.txt](https://github.com/desktop-jun/skydive-dot-mic-bridge/releases/download/v2.0.0/SHA256SUMS.txt) · [Release notes and licenses](https://github.com/desktop-jun/skydive-dot-mic-bridge/releases/tag/v2.0.0)

**v2.0.0 is unsigned.** Before running `skydive-dot-mic-bridge.exe`, compare its SHA-256 hash with the value in `SHA256SUMS.txt` for this release.

**v2.0.0 は未署名です。** 起動前に、`skydive-dot-mic-bridge.exe` の SHA-256 ハッシュを同じリリースの `SHA256SUMS.txt` にある値と照合してください。

Japanese and English are included in the same file. The app follows the Windows display language, and you can change the language in Settings.

日本語と英語のどちらも同じファイルで使えます。Windows の表示言語に合わせて切り替わり、設定でも変更できます。

[Code signing policy](CODE_SIGNING.md) · [Privacy policy](PRIVACY.md) · [Verified hardware](docs/COMPATIBILITY.md) · [Build records](https://github.com/desktop-jun/skydive-dot-mic-bridge/actions/workflows/ci.yml)

## Moving from v1.x

v1.x was called Skydive Mic Bridge (`smb-app.exe`). Turn off **Start at sign-in** in the old app and select **Safe exit** before you start v2.0.0. Don't run both at the same time. Settings are not carried over.

v1.x（Skydive Mic Bridge、`smb-app.exe`）をお使いの場合は、旧アプリの「ログイン時に自動起動」をオフにし、「安全終了」で終了してから v2.0.0 を起動してください。同時には使えません。設定は引き継がれません。

## Before running

Open PowerShell in the download folder. Compare the output with the `skydive-dot-mic-bridge.exe` entry in the checksum file for this release. If they differ, do not run the file. An equal hash checks the file against the published value but cannot identify its publisher.

```powershell
(Get-FileHash -LiteralPath .\skydive-dot-mic-bridge.exe -Algorithm SHA256).Hash
```

The app runs with normal privileges. Selecting **Connect to Skydive…** requests administrator approval for the built-in helper that controls Skydive. Dot doesn't need it.

起動前に、上記コマンドの結果を同じバージョンの `SHA256SUMS.txt` と照合してください。一致しない場合は起動しないでください。アプリは一般ユーザー権限で動きます。「Skydive に接続…」を押したときに、Skydive を操作する内蔵ヘルパーを管理者権限で実行する確認画面が表示されます。Dot だけを使う場合は不要です。

[使い方](README.md#使い方) · [Getting started](README.en.md#getting-started)

## Removal

1. Turn off **Start with Windows** if enabled. Select **Quit** to close the tray app.
2. Delete the downloaded executable. To remove settings, saved diagnostics and local WebView2 data, delete the app's own folder, `%LOCALAPPDATA%\SkydiveDotMicBridge`. If you used v1.x, its folder is `%LOCALAPPDATA%\SkydiveMicBridge`.
3. Remove any reports exported elsewhere if you no longer need them.

「ログイン時に自動起動」をオフにし、「安全終了」でアプリを終了してから実行ファイルを削除します。設定も消す場合は、上記の専用フォルダーを削除してください。v1.x を使っていた場合は、旧版のフォルダーも削除できます。別の場所に書き出した診断レポートは個別に削除できます。
