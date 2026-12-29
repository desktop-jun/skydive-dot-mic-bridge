# Skydive Mic Bridge · Downloads

Use the lower button on a DJI wireless microphone to start or stop voice input and interrupt a running Skydive task on Windows 11 x64. To use the app, download **smb-app.exe**. The two additional executables in the release are developer tools.

DJI ワイヤレスマイクの下側ボタンで、Windows 版 Skydive の音声入力や実行中の作業を操作できます。通常の利用に必要な実行ファイルは **smb-app.exe** だけです。

## v1.1.0 · Windows 11 x64

[Download smb-app.exe](https://github.com/desktop-jun/skydive-mic-bridge/releases/download/v1.1.0/smb-app.exe) · [SHA256SUMS.txt](https://github.com/desktop-jun/skydive-mic-bridge/releases/download/v1.1.0/SHA256SUMS.txt) · [Release notes and licenses](https://github.com/desktop-jun/skydive-mic-bridge/releases/tag/v1.1.0)

The app uses Japanese when the Windows display language is Japanese and English otherwise. Both languages are included in the same file.

Windows の表示言語が日本語なら日本語、それ以外なら英語で起動します。どちらの言語も同じファイルで使えます。

**v1.1.0 is unsigned.** Before running `smb-app.exe`, compare its SHA-256 hash with the value in `SHA256SUMS.txt` for this release.

**v1.1.0 は未署名です。** 起動前に、`smb-app.exe` の SHA-256 ハッシュを同じリリースの `SHA256SUMS.txt` にある値と照合してください。

[Code signing policy](CODE_SIGNING.md) · [Privacy policy](PRIVACY.md) · [Verified hardware](docs/COMPATIBILITY.md) · [Build record](https://github.com/desktop-jun/skydive-mic-bridge/actions/runs/52529213563)

## Before running

Open PowerShell in the download folder. Compare the output with the `smb-app.exe` entry in the checksum file for this release. If they differ, do not run the file. An equal hash checks the file against the published value but cannot identify its publisher.

```powershell
(Get-FileHash -LiteralPath .\smb-app.exe -Algorithm SHA256).Hash
```

After launch, selecting **Connect to Skydive…** requests administrator approval for the built-in helper that controls Skydive. The main window runs with normal privileges.

起動前に、上記コマンドの結果を同じバージョンの `SHA256SUMS.txt` と照合してください。一致しない場合は起動しないでください。「Skydive に接続…」を選んだときに、連携用の補助機能を管理者権限で実行する確認画面が表示されます。

[使い方](README.md#使い方) · [Getting started](README.en.md#getting-started)

## Removal

1. Turn off **Start at sign-in** if enabled. Select **Safe exit** to quit the tray app.
2. Delete the downloaded executable. To remove settings and local WebView2 data, delete the app's own folder, `%LOCALAPPDATA%\SkydiveMicBridge`.
3. Remove any reports exported elsewhere if you no longer need them.

「ログイン時に自動起動」をオフにし、「安全終了」でアプリを終了してから実行ファイルを削除します。設定も消す場合は上記の専用フォルダーを削除してください。別の場所に書き出した診断レポートは個別に削除できます。
