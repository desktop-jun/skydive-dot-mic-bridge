# Skydive Mic Bridge

[English](README.en.md) · v1.0.0 · Windows 11 x64 · [MIT](LICENSE)

[ダウンロードと削除方法](DOWNLOAD.md) · [Code signing policy](CODE_SIGNING.md) · [プライバシーポリシー](PRIVACY.md)

DJI Mic Mini 2S の **下側ボタン** を 1 回押すと、Windows 版 Skydive の音声入力が始まります。もう一度押すと聞き取りが止まります。Skydive が作業中のときは、同じボタンを 1 回押すとその作業を停止できます。

**標準レシーバーとモバイルレシーバーの両方に対応。** いつものレシーバーを USB で挿すだけで使え、Windows との Bluetooth ペアリングも追加ドライバーも不要です（両レシーバーの実機でボタンの 1 回押し検出を確認済み）。

[使い方](#使い方) · [対応機器](#対応機器) · [安全性](#安全性とプライバシー) · [動作確認](#動作確認)

## 使い方

**v1.0.0 は未署名です。** 今後のリリースで SignPath Foundation による署名の利用を希望しています。[コード署名の方針](CODE_SIGNING.md)

Skydive Mic Bridge は、Windows のタスクトレイに常駐する軽量なアプリです。

1. このリポジトリの **[Releases](https://github.com/desktop-jun/skydive-mic-bridge/releases/latest)** から `smb-app.exe` をダウンロードします。実行に必要なのはこの 1 ファイルだけです。

   <details>
   <summary>起動前にファイルを確認する（SHA-256）</summary>

   `smb-app.exe` は未署名です。保存先のフォルダーで PowerShell を開き、次のコマンドを実行します。

   ```powershell
   (Get-FileHash -LiteralPath .\smb-app.exe -Algorithm SHA256).Hash
   ```

   表示された値を、同じリリースの `SHA256SUMS.txt` にある `smb-app.exe` の値と照合してください。大文字と小文字は区別しません。値が異なる場合は起動しないでください。

   </details>

2. レシーバーを PC に接続し、Skydive と `smb-app.exe` を起動します。
3. 初回は Skydive Mic Bridge で **「Skydive に接続…」** を押して Windows の確認画面で許可し、続けて **「許可を始める…」** を押して 60 秒以内にマイクの下側ボタンを 1 回押します。以後は下側ボタン 1 回で音声入力の開始・停止や、進行中の作業の停止ができます（許可はいつでも **「許可を取り消す」** で戻せます）。

![Skydive Mic Bridge のホーム画面（ライトモード）](docs/images/home-light.png)

*画面はプレビュー用のモックです。*

## 対応機器

| DJI Mic Mini 2S | USB ID | 下側ボタンの 1 回押しの検出 |
| --- | --- | --- |
| **標準レシーバー** | `2CA3:4015` | 実機確認済み |
| **モバイルレシーバー** | `2CA3:4011` | 実機確認済み |

ほかの DJI Mic シリーズの USB レシーバーも、DJI の VID `2CA3` と Consumer Control の音量＋（`0x00E9`）を備えていれば、受信機を 1 台だけ接続し、下ボタンで許可して使えます。標準・モバイルレシーバー以外は互換仕様に基づく対応で、実機確認は行っていません。

ボタン操作には Windows 標準の HID ドライバーを使います。WinUSB 経由の Bulk 通信（標準 `MI_04`、モバイル `MI_06`）は通常の操作には不要で、実機では未確認です。

素早い 2 回押しや長押しは、機器が個別の信号を出さないため使えません。

## 安全性とプライバシー

- **本体録音やマイク本来の機能を邪魔しない**　DJI 機器へのアクセスは完全読み取り専用です。ファームウェア・機器設定・本体ストレージには一切触れず、上側ボタン（電源・本体録音）や PC 側への音声録音もそのまま使えます。
- **音量とマイク設定**　Skydive の操作中だけ、下側ボタンで音量が上がるのを自動で防ぎます。設定は不要で、キーボードの音量キーはそのまま使えます。Windows のオーディオ設定や既定のマイクも変更しません。
- **誤操作の防止**　Skydive の状態を確認できないときは、操作を送りません。
- **プライバシー**　Skydive Mic Bridge はネットワーク通信を行いません。ウィンドウのタイトルは伏せて扱います。

<details>
<summary>管理者権限を使う範囲</summary>

通常は一般ユーザー権限で動作します。初回接続時だけ、アプリが同じ `smb-app.exe` を管理者権限で起動し、Skydive との連携に必要な処理を別のプロセスで行います。

このモード（`--skydive-helper`）では、WebView2 の起動、HID 機器へのアクセス、設定の読み込みを行いません。

[安全設計の詳細](docs/SAFETY.md)

</details>

## 動作確認

| 機能 | 実機で確認済み | v1.0.0 で実機未確認 |
| --- | --- | --- |
| 音声入力の開始・停止 | モバイルレシーバーは v1.0.0、標準レシーバーは開発版で確認 | 標準レシーバーと v1.0.0 の組み合わせ |
| 作業の停止 | モバイルレシーバー（v1.0.0）で、作業開始直後（入力欄）と実行中（ステータス表示）のどちらも下側ボタン 1 回で停止できることを確認 | 標準レシーバーでの作業停止、停止ボタンの配置が異なる入力画面での操作 |
| 音量の制御 | 下側ボタンによる音量アップの抑止 | 操作中だけ自動で抑止する新しい制御 |

自己診断（`--self-check`）も実機で確認済みです。

<details>
<summary>その他の未検証項目</summary>

- Skydive を起動するショートカットキーの送信
- 送信機（TX）2 台の同時使用
- トレイアイコンの点滅、通知、WebView2 の解放

</details>

[機器別の対応状況と検証記録](docs/COMPATIBILITY.md)

## 開発資料

[変更履歴](CHANGELOG.md) · [脆弱性の報告](SECURITY.md)

<details>
<summary>ビルド・診断・WinUSB</summary>

- ビルドや開発には、[開発ガイド](CONTRIBUTING.md)と[設計資料](docs/ARCHITECTURE.md)を参照してください。
- `smb-diag.exe` と `smb-skydive-helper.exe` は、診断や開発で必要な場合にだけ使います。
- WinUSB から標準ドライバーに戻す際は、[通信仕様メモ](docs/PROTOCOL_NOTES.md)で対象のインターフェイスを確認してください。

</details>

## ライセンス

Skydive Mic Bridge は [MIT ライセンス](LICENSE) で公開している独立したオープンソースプロジェクトです。DJI および OpenAI とは関係ありません。

開発にあたり、GPL-3.0 の `piedol/lavdeck` は参照していません。

[サードパーティに関する表記](THIRD_PARTY_NOTICES.md)
