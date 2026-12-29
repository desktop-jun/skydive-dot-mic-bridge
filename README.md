# Skydive Mic Bridge

[English README](README.en.md) | [Architecture](docs/ARCHITECTURE.md) | [Safety](docs/SAFETY.md) | [Compatibility](docs/COMPATIBILITY.md) | [Protocol Notes](docs/PROTOCOL_NOTES.md)

![ホーム画面のプレビュー（モックデータ）](docs/images/home-light.png)

*モックデータによるプレビュー画面です。実際の表示とは一部異なる場合があります。*

## はじめの 3 ステップ

1. **接続** — `smb-app.exe` を起動し、ホームの「Skydive に接続…」を押します（初回のみ管理者の確認）。追加のファイルは要りません（`smb-app.exe` 1 ファイルで完結します）。
2. **許可** — 「許可を始める…」を押し、60 秒以内にマイクの下ボタンを 1 回押します。
3. **下ボタンで開始・停止を確認** — Skydive の聞き取りが始まれば成功です。止めるときは、もう一度下ボタンを押すか、画面の「停止」を押します。

- 許可はいつでも「許可を取り消す」で取り消せます。
- 配布ファイルは `smb-app.exe`（本体）の 1 つだけで動きます。診断用の `smb-diag.exe` と、開発・診断用の単発 CLI `smb-skydive-helper.exe` は任意です。
- 対応環境は Windows 11 x64 です。コード署名はありません（未署名）。
- ダウンロードしたファイルは `SHA256SUMS.txt` と照合できます: `Get-FileHash -Algorithm SHA256 .\smb-app.exe`

DJI Mic Mini 2S（標準レシーバー `2CA3:4015`）× Windows 版 Skydive のための、**軽量・ローカル完結の常駐ブリッジ**です。

DJI レシーバーの下側リンクボタン押下を HID（Consumer Control）から読み取り、下ボタンの操作を許可した受信機（または「ON」にしたマイク）の押下だけを Skydive の聞き取り開始／停止／タスク停止へ変換します。**ドライバーの変更は不要**で、トレイ常駐アプリ `smb-app.exe` は単体の実行ファイルです（画面表示には Windows 11 標準の Microsoft Edge WebView2 Runtime を使います。画面は実行ファイルに埋め込み、外部のページは読み込みません）。

> **Status: 0.2.0 — 実機確認は一部のみです。**
> 実機で確認済みなのは、標準 RX `2CA3:4015` の HID COL01 単押し、`--self-check`、および **`smb-app.exe` → UAC → `smb-skydive-helper.exe`（名前付きパイプ）→ 実際の `Skydive.exe` の聞き取り開始・停止**（下ボタンの単押しで `ListeningStarted` / `ListeningStopped`）と DJI 音量＋抑止（累計 9 回）です。ヘルパー接続中に PC 全体が重くなる不具合の修正後は、ヘルパーの CPU 時間が 0.17 秒にとどまり、PC の遅延は出ませんでした（プロジェクト側の実機確認、2026-12-27）。
> この確認のあとに入れた変更（「一時停止」スイッチの廃止、開始の確認待ちを 6 秒へ延長、遅れて始まった聞き取りの確認、ピルが出ない表示でも止められるようにする判定、および `smb-app.exe --skydive-helper` として自分自身を昇格起動する単一バイナリ化）は単体テスト・自動テストのみで、**実機では再確認していません**。
> タスクの停止、起動ショートカットの送信、モバイル RX `2CA3:4011` の Bulk（`MI_06`）、WinUSB バインド後の Bulk 実測、2 台同時 TX、トレイの点滅・通知・WebView2 の解放は **未確認（Unverified）** です（モバイル RX `2CA3:4011` のゼロドライバ HID 単押し操作は実機確認済み、2026-12-29）。詳細は [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) を参照してください。

---

## 目次

- [はじめの 3 ステップ](#はじめの-3-ステップ)
- [できること](#できること)
- [5 つの設計思想](#5-つの設計思想)
- [安全宣言と変更しないこと](#安全宣言と変更しないこと)
- [実機で確認できていること / 制約・未確認事項](#実機で確認できていること--制約未確認事項)
- [クイックスタート](#クイックスタート)
- [smb-diag による読み取り専用診断](#smb-diag-による読み取り専用診断)
- [smb-app.exe の使い方](#smb-appexe-の使い方)
- [アンインストール](#アンインストール)
- [任意の WinUSB を使った場合の完全復元手順](#任意の-winusb-を使った場合の完全復元手順)
- [リポジトリ構成](#リポジトリ構成)
- [ドキュメント](#ドキュメント)
- [ライセンス](#ライセンス)

---

## できること

> 以下のうち実機で確認済みなのは、標準 RX `2CA3:4015` の HID COL01 単押し、ヘルパー経由での聞き取りの開始・停止、DJI 音量＋抑止です。タスクの停止、未起動からの起動、上限時間による自動停止はモック／単体テストでの検証にとどまります（[docs/COMPATIBILITY.md](docs/COMPATIBILITY.md)）。

- **下側リンクボタン単押し → Skydive 操作**: 「マイクの下ボタンを1回押して許可」で受信機を一度許可し、「下ボタンで Skydive を操作」が ON の間だけ単押しを対象にします（WinUSB で TX を個別に識別できる場合はマイクごとに ON/OFF）。許可は同じ受信機につながるすべてのマイクが対象です。操作を止めるスイッチはこの 1 つだけです（以前あった右上の「一時停止」は同じことの二重の切り替えだったので廃止しました）。OFF にすると普通のマイクとして使えます。
  - Skydive 待機中（`IdleNotListening`）→ 聞き取り開始
  - 聞き取り中（`Listening`）→ 聞き取り停止（ピルが出ない表示や「Starting voice…」などの音声状態でも、止めるボタンを 1 つに特定できれば止められます。この部分は実機未確認）
  - タスク実行中（`TaskRunning`）→ タスク停止（「1回押しで起動と開始」：既定 ON）
  - Skydive 未起動（`NotRunning`）→ 起動ショートカット（既定 `Ctrl+Shift+Space`。解除も可）を送って起動を試行
  - 状態不明（`Unknown`）→ **必ず無操作**
- **Fail-Closed の TX 帰属判定**: シリアル等で TX を特定できない場合（2 台同時接続・未登録など）は推測せず、操作を発火しません。
- **6 色の状態表示**: 緑（準備 OK）・青（聞き取り中、トレイは点滅）・紫（作業中）・灰（停止中）・黄（確認が必要）・赤（停止を確認できない）を画面とトレイアイコンに出し、押しても何もしなかった場合はその理由を表示します。
- **聞き取りの上限時間**: このアプリが始めた聞き取りは既定 10 分で自動停止します（変更・OFF 可）。
- **省メモリの常駐**: ウィンドウをトレイへ隠すと WebView2 を破棄し、開くときに作り直します（削減量は未計測）。
- **正直な音声経路表示**: ボタンの動作モードと、実際の音声経路（モノラル混合／独立ステレオ／Safety Track 混合／分離未確認）を別物として表示します。
- **DJI 音量＋の自動抑止（設定不要）**: 下ボタンで Skydive を操作できる間（受信機接続済み・下ボタン許可済み・「下ボタンで Skydive を操作」ON）だけ、下側ボタンで DJI レシーバーが送る音量＋（`Consumer: Volume Increment`）を自動で抑止します（設定はありません）。ほかのキーボードの音量＋キーには一切干渉しません。
- **匿名診断レポート**: シリアルを自動マスクし、音声データを含まない JSON を出力します。
- **Skydive に接続（管理者確認）**: Skydive.exe は High 整合性＋UIAccess で動くため、通常権限の `smb-app.exe` からは UIA で操作できません（UIPI）。このとき画面は「Skydive に接続していません」になり、「Skydive に接続…」ボタンを表示します。押すと初回のみ UAC 確認が出て、**`smb-app.exe` 自身を裏の極小ヘルパーモード（`--skydive-helper`）で昇格起動**し（同じ 1 ファイル。単一インスタンス判定・GUI・WebView2・HID・設定読込は一切行いません）、名前付きパイプ経由で Skydive の操作（マイク開始/停止・タスク停止）だけを依頼します。ヘルパー未接続の間、下ボタンを押しても Skydive は操作しません（状態の読み取りと表示は通常権限のまま）。
- **WASAPI 実測バッジ**: Skydive カードに「いま Skydive がマイクを使っています／使っていません／未確認」を、Windows の WASAPI で実測した結果として常時表示します（音声経路は変更しません）。

## 5 つの設計思想

| 原則 | 意味 |
| --- | --- |
| **Zero-Mutation Hardware Contract** | ファームウェア更新、機器設定変更、ストレージ初期化、時計同期、ドライバー自動変更、Windows オーディオ／既定マイク変更を一切行わない。許可された読み取り専用操作は型レベルで `PassiveListenOnly` と `DumlV2GetVersion` の 2 種類のみで、実際に送信できるのは Get version だけ。 |
| **Fail-Closed Attribution** | TX を 1 台に特定できないときは「たぶんこれ」と推測せず、必ず `Ambiguous`／無操作に倒す。手動バインドはユーザー明示・単一 RX・TX 観測 0 件のときだけ許可し、再接続・2 台目・スリープ復帰・終了で自動失効する。 |
| **Truthful Signal Path** | モード（通常／Skydive）と音声経路（混合／分離）を混同しない。未確認の機能を「対応済み」と表示しない。 |
| **Evidence-First Capabilities** | 機能は `Verified` / `Unverified` / `Unsupported` の 3 状態で管理し、`Verified` の根拠（実機での観測）があるものだけを動作に使う。二連続押しは実機の HID で反応がないため、画面に設定を置かない。 |
| **Extensible Pipeline** | 「受信 → 帰属 → 正規化イベント → モード判定 → ジェスチャー → `ActionTarget`」の 6 段構成。`ActionTarget` を差し替えれば Skydive 以外の対象にも拡張できる。 |

## 安全宣言と変更しないこと

このプロジェクトは、**DJI 機器の状態と、Windows のオーディオ・ドライバー設定を一切書き換えません**。書き込むのは、アプリ専用の設定ファイル（`%LOCALAPPDATA%\SkydiveMicBridge`）と、ユーザーが明示的に ON にした場合の自動起動レジストリ値だけです（一覧は [docs/SAFETY.md](docs/SAFETY.md) の「What the tool does write」を参照）。

**絶対に行わないこと**

- DJI 機器へのファームウェア更新・DFU／ブートローダー操作
- DJI 機器の設定変更（時計同期 `0x0033`、設定書き込み `0x5B/0x01`、TX ストレージ初期化 `0x0007` など）
- Windows ドライバーの自動変更・自動置換（WinUSB のバインドも自動では行いません）
- Windows のオーディオ設定・既定マイクの変更
- プロセスへの注入、非公開 API の利用、固定座標クリック
- 上側ボタン（電源／録音）への AI 操作割り当て
- 通常モードの TX 押下や、他社キーボードの音量＋キーを妨害すること

**終了・操作 OFF 時の約束**

- 音量＋抑止フック（`WH_KEYBOARD_LL`）は、設定不要の自動抑止です。「下ボタンで Skydive を操作」が ON で、下ボタン操作（受信機接続済み・下ボタン許可済み）が可能なとき、かつ GUI 稼働中のときだけ専用スレッドに設置します。「下ボタンで Skydive を操作」を OFF にしたとき、許可を取り消したとき、受信機の接続が切れたとき、終了時は必ず `UnhookWindowsHookEx` で解除します（操作できない間は、音量＋は普段どおり上がります）。
- 「下ボタンで Skydive を操作」を OFF にすると、このアプリが始めた聞き取りは停止を試みます。
- `--self-check`・単体テスト・モック経路では、構造上フックを設置しません（ゲートが存在しない）。
- Windows 起動時の自動起動は**初期 OFF**です。ユーザーが明示的に ON にしたときだけ `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` を更新し、OFF で削除します。

**極小昇格ヘルパー（`smb-app.exe --skydive-helper`）の約束**

Skydive.exe の操作だけを切り離した**極小の裏方モード**です。`smb-app.exe` は 1 ファイルのままで、通常の起動では昇格しません。

- 起動と接続: 画面の「Skydive に接続…」を押したときだけ、同じ `smb-app.exe` を `--skydive-helper --pipe <name> --parent-pid <pid> --token <token>` 付きで `ShellExecuteExW("runas")` 起動します（初回のみ UAC 確認）。このモードは単一インスタンス判定・GUI・WebView2・HID・設定読込を一切行わず、名前付きパイプのサーバーループとしてだけ動きます。パイプ名は `\\.\pipe\smb-skydive-helper-<ランダム>`、DACL は**現ユーザー SID 限定**、`FILE_FLAG_FIRST_PIPE_INSTANCE` と `PIPE_REJECT_REMOTE_CLIENTS` を使い、1 回限りのランダムトークンでハンドシェイクします。ヘルパーは接続先サーバー PID が `--parent-pid` と一致し、同一ユーザー SID であることを確認してから接続します。親プロセスが終了するかパイプが切れると即座に終了します（孤児化しません）。`smb-app.exe` の終了時・安全終了時には必ず `Shutdown` を送って切断します。
- 受け付けるのは **Ping / Snapshot / Invoke（待機中→聞き取り開始、聞き取り中→停止、タスク停止） / Shutdown の 4 動詞だけ**です。HWND・座標・要素名は受け取らず、Invoke の直前にヘルパー自身が Skydive の状態を再確認します。
- タスク名などの文字列はパイプにもログにも流しません（ヘルパーが返す状態にはウィンドウ見出しの種類 `TitleKind` だけが入ります）。
- 直接依存は `serde` / `serde_json` / `smb-core` / `smb-skydive` のみです（`windows` は `smb-skydive` 経由の推移依存）。WebView2（`wry`）・HID・ネットワーク・ファイル書き込みは持ちません。この裏方モードは `smb-app.exe` に内蔵されているため、`smb-app.exe` と同じクレート（同じ依存）でビルドされます。`smb-skydive-helper.exe` は同じ実装を単発 CLI（`snapshot` / `invoke` / `serve-pipe`）として使うための任意の開発・診断用ツールです。
- **残存リスク（無署名ローカル昇格）**: このプロジェクトは無署名のローカルビルドです。昇格ヘルパーを実行すると Windows は UAC 確認を表示しますが、コード署名による発行元の保証はありません。配布物を入手した場所を確認し、求められたときだけ「はい」を押してください。ヘルパーは UAC で承認された範囲（管理者権限）で動きますが、行えることは上記の 4 動詞と、Skydive のボタン操作（UIA の Invoke）だけです。

**「絶対に安全」とは言えません**

- ソフトウェアの不具合や OS・ドライバーの挙動まで保証するものではありません。本ツールが**構造上行わない操作**と、**ユーザー環境に依存する範囲**（Skydive 側の UI 変更、Windows のキーボードフックの挙動など）を区別して記載しています。
- 抑止フックは正規の Win32 API（`WH_KEYBOARD_LL`）のみを使いますが、アンチウイルス製品がキーボードフックを誤検知する場合があります。オプトイン OFF 時と `--self-check` ではフックが設置されない設計です（[SECURITY.md](SECURITY.md) 参照）。

## 実機で確認できていること / 制約・未確認事項

### 実機で確認できていること（標準 RX `2CA3:4015`・1 台・`2026-12` 時点）

- 下側リンクボタン単押しで、HID COL01（UsagePage `0x000C` / Usage `0x0001`、ReportID `0x06`）に `06 01` が届き、1〜3 ms 後に `06 00`（`Consumer: Volume Increment 0x00E9`）が届くことを実測しました。
- COL01 のレポートは 2 バイトのみで、**TX 固有 ID を含みません**（RX 単位のイベント）。
- 素早い 2 回押しは、ハードウェア側から HID に出力されませんでした（→ 二連続押しは未確認として扱い、既定では使いません）。
- 1 台運用では、TX を通常モードのままにすれば通常のマイクとして併用できます。
- 緑点灯状態での単押し操作と、DJI 音量＋抑止が実機で成功しました。素早い 2 回押しはハードウェアが反応せず、ケースへの出し入れでは HID COL03 にイベントが 1 件も届きませんでした（プロジェクト側の実機確認、`2026-12`。現在のビルドでは再確認していません）。
- `smb-app.exe --self-check` が exit 0 で完了し、実行前後で `HKCU\...\Run`・DJI の PnP 状態・Windows オーディオ構成が変わらないことを確認しました。
- ライブ起動の GUI スモークで、RX 検出・HID COL01 接続・WinUSB 未バインド時の表示・抑止フックの設置→OFF→解除→安全終了（exit 0）をログで確認しました。
- 極小昇格ヘルパー `smb-skydive-helper.exe` の単発 CLI で、実機 Skydive に対する `invoke mic`（待機中→聞き取り中）と `invoke stop`（聞き取り中→待機中）が**両方とも confirmed（exit 0）** で成功しました。`snapshot` は読み取り専用で exit 0 です（`--self-check` は 56 項目合格）。
- **`smb-app.exe` の画面から UAC を経て `smb-skydive-helper.exe` に名前付きパイプで接続し、下ボタンの単押しで実際の `Skydive.exe` の聞き取りを開始・停止できました**（ログで `ListeningStarted` / `ListeningStopped` を確認）。同じ実行で DJI 音量＋抑止が累計 9 回働きました（プロジェクト側の実機確認、2026-12-27）。
- ヘルパー接続中に PC 全体が極端に重くなる不具合を修正したあと、同じ構成でヘルパーの CPU 時間は 0.17 秒にとどまり、PC の遅延は出ませんでした（同上）。
- 同じ実機ログで、Skydive が「Starting voice…」から「Listening」になるまで 2.5〜4 秒かかり、当時の 2.5 秒の確認待ちでは 5 回中 4 回が「開始を確認できませんでした」になった直後に聞き取りが始まっていました。これを受けて確認待ちを 6 秒に延ばし、待ちのあとで始まった聞き取りも確認済みとして扱うようにしました（この変更後の実機確認は未実施）。

### 制約・未確認事項（Unverified）

- **モバイル RX `2CA3:4011`**: ゼロドライバ HID（`MI_00 COL01`、3 バイト入力レポート）での下ボタン単押し操作は実機確認済み（2026-12-29）。`MI_06` Bulk（v1 ハートビート）は実機未確認です。
- **`2CA3:4115` / DJI Mic 3（同一 PID `4015`、`DM303_RX`）**: 実機では未確認です。
- **WinUSB バインド後の Bulk 実測**: 実機の MI_04 は未バインド（問題コード 28）で、Bulk 経由の 14 桁シリアル・バッテリー・音声モード取得はモックテストのみです。
- **最終ビルドでの再確認**: 上の実機確認は「一時停止」スイッチの廃止・6 秒の確認待ち・遅れて始まった聞き取りの確認を入れる前のビルドで行いました。さらに、`smb-app.exe` 自身を `--skydive-helper` で昇格起動する単一バイナリ化のあとは、実機ではなく自動テスト（内蔵ヘルパーモードと名前付きパイプの往復）でのみ確認しています。いずれも実機では再確認していません。
- **タスクの停止（「1回押しで起動と開始」）・起動ショートカット送信・上限時間による自動停止**: モックテストのみで、実機での確認は未実施です。
- **2 台同時 TX の実機テスト**: モックテストのみです。
- **トレイと画面の一部**: 画面は実機で起動し、聞き取り中の青い表示まで確認しました。6 色トレイの各色、青の点滅、バルーン通知、WebView2 の破棄と再生成、トレイメニューの「下ボタンで Skydive を操作」は単体テストのみです。
- **二連続押し・長押し**: 実機の HID では反応がありません。二連続押しの設定は画面から撤去しました。
- **自動起動の実レジストリ書き込み**: モックテストのみです（`--self-check` では未変更を確認）。
- **音声経路（ステレオ／Safety Track の実際の分離）**: 実機での分離確認は未実施で、UI 上も「分離未確認」と表示されます。

## クイックスタート

### 必要なもの

- Windows 11 x64（Windows 10 は未確認）
- Microsoft Edge WebView2 Runtime（Windows 11 には標準搭載）
- Rust 1.100（2021 edition、ソースからビルドする場合）でビルド確認
- DJI Mic Mini 2S 標準レシーバー（`VID_2CA3` / `PID_4015`）
- Skydive for Windows（聞き取りの開始・停止は実機確認済み。タスク停止・起動ショートカットは未確認。UI 状態の判定は Skydive.exe のトップレベルウィンドウのみを対象）

### ビルドと検証

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace

# 読み取り専用スモーク（GUI は開かず、モック経路で設定初期化と安全終了を実行）
.\target\release\smb-app.exe --self-check
# exit code 0 なら合格（GUI サブシステムのため標準出力は表示されません）
```

生成物:

- `target\release\smb-app.exe` — トレイ常駐アプリ。**この 1 ファイルだけで動作します**（約 2 MiB。画面表示中は WebView2 のプロセスが追加でメモリを使います）。「Skydive に接続…」を押したときは、同じ `smb-app.exe` を `--skydive-helper` 付きで昇格起動して裏方として使います
- `target\release\smb-skydive-helper.exe` — 任意。同じ実装を単発 CLI（`snapshot` / `invoke` / `serve-pipe`）として使う開発・診断用ツールで、**無くても `smb-app.exe` は動きます**
- `target\release\smb-diag.exe` — 読み取り専用の診断 CLI（約 1.14 MiB）

## smb-diag による読み取り専用診断

`smb-diag.exe` は DJI 機器へコマンドを送らず、ドライバー・オーディオ設定・ファームウェアに一切触れません。`watch-bulk` の `--allow-get-version` を明示したときだけ、許可リストにある読み取り専用の Get version を 1 回送ります。

| コマンド | 内容 |
| --- | --- |
| `smb-diag probe` | DJI の HID コレクション、PnP デバイス状態、Windows のキャプチャエンドポイントを表示 |
| `smb-diag watch-hid --seconds 30` | DJI HID コレクションと Windows Raw Input を監視し、Report を 16 進表示 |
| `smb-diag probe-skydive` | 起動中の `Skydive.exe` の UI Automation ツリーを表示（未起動ならその旨を表示） |
| `smb-diag watch-bulk --seconds 30` | MI_04 / MI_06 が WinUSB バインド済みの場合のみ、Bulk IN を受動監視。未バインドならドライバーを変更せず案内を表示 |
| `smb-diag watch-bulk --seconds 30 --allow-get-version` | 上記に加えて許可リストの Get version を 1 回送信（読み取り専用） |
| `smb-diag export-report --out report.json` | シリアルを自動マスクした匿名診断 JSON を出力（Issue 添付用） |

例:

```powershell
.\target\release\smb-diag.exe probe
.\target\release\smb-diag.exe watch-hid --seconds 10
.\target\release\smb-diag.exe export-report --out .\report.json
```

## smb-app.exe の使い方

1. `target\release\smb-app.exe` を起動すると、タスクトレイに常駐します（ダッシュボードが開きます）。
2. ホームの「許可を始める…」を押し、60 秒の待ち受け中に手元のマイクの下ボタンを1回押します（この1回では Skydive を操作しません）。
3. 画面に「Skydive に接続していません」と出たら、**「Skydive に接続…」** を押します。初回のみ UAC 確認が出ます。確認できると Skydive の「接続」が「接続済み」に変わり、下ボタンで Skydive を操作できるようになります（キャンセルした場合は未接続のままで、下ボタンを押しても Skydive は操作しません）。「切断」でいつでも未接続に戻せます。
4. 以後は「下ボタンで Skydive を操作：ON / OFF」で切り替えます（操作を止めたいときも、このスイッチを OFF にします。トレイの右クリックメニューからも切り替えられます）。「許可を取り消す」でいつでも元に戻せます。
5. Skydive の「マイクの使用」（使用中／未使用／未確認）は、Windows の WASAPI で実測した Skydive のマイク使用状態です（未取得なら正直に「未確認」と表示します）。
6. **2 台の TX を個別に識別したい場合**は、任意で MI_04 に WinUSB をバインドし、パッシブ Bulk から 14 桁シリアルを取得します（本アプリはドライバーを自動変更しません）。観測できたマイクごとのカードが表示されます。
7. 画面は上の切り替えで 3 つに分かれています。各行の説明は、項目名の横の「?」にマウスを重ねると出ます。
   - 「ホーム」— いまの状態と「いま下ボタンを押すと…」、最後に押したときの結果、Skydive（接続・状態・マイクの使用）、マイクの下ボタン（ON/OFF と許可）
   - 「設定」— 起動ショートカット（既定 `Ctrl+Shift+Space`。Windows 版 Skydive のツールチップで確認した値。クリックしてキーを同時押しすると記録し、「既定」「クリア」ボタンもあります）、「1回押しで起動と開始」（既定 ON）、聞き取りの自動停止（既定 10 分。ポップアップから「5分後 / 10分後 / 30分後 / オフ / 時間を指定…」を選択）、自動起動（初期 OFF）。見出し「安全」には聞き取りの自動停止のみが入り、下ボタンの音量アップは設定ではなく自動で、末尾に「下ボタンで Skydive を操作できる間は、DJI 下ボタンの音量アップを自動で防ぎます。」と脚注で表示します。
   - 「診断」— Dry-Run、検出方法と任意の WinUSB ガイド、機能の確認状態、ログ、匿名ログのコピー、匿名診断 JSON の保存
8. 終了は「診断」の「安全終了」ボタン（またはトレイメニュー）から行います。× ボタンはトレイへの格納です。
9. 設定は `%LOCALAPPDATA%\SkydiveMicBridge\config.json` に保存されます。破損時は安全な既定値にフォールバックし、警告をログに残します。

## アンインストール

1. ダッシュボードで自動起動が OFF であることを確認します（ON の場合は「設定」タブで OFF にします）。
2. 「安全終了」でアプリを終了します（抑止フックがある場合は解除されます）。
3. `smb-app.exe`（と任意で置いていた場合は `smb-diag.exe`・`smb-skydive-helper.exe`）を削除します（ヘルパーモードは `smb-app.exe` が起動したときだけ動き、終了時に切断・終了するため、残るプロセスはありません）。
4. 設定も消す場合は `%LOCALAPPDATA%\SkydiveMicBridge` フォルダーを削除します（設定・診断レポート・WebView2 のデータの出力先）。
5. 任意で WinUSB をバインドしていた場合は、次節の手順で元に戻します。

本アプリはサービス、常駐ドライバー、カーネルドライバー、スタートアップ以外のレジストリ項目を残しません。

## 任意の WinUSB を使った場合の完全復元手順

本アプリは WinUSB のバインドを自動では行いません。ユーザーが任意のツール（例: Zadig）で **MI_04（または MI_06）の子インターフェースだけ** に WinUSB をバインドした場合の戻し方です。**MI_01（オーディオ）や複合デバイス全体は削除しないでください。**

1. アプリを「安全終了」し、自動起動が OFF であることを確認します。
2. デバイスマネージャーを開きます（Win + X → デバイスマネージャー）。
3. 「ユニバーサル シリアル バス デバイス」または「その他のデバイス」配下で、ハードウェア ID に `VID_2CA3` を含む MI_04（`com.dji.mic`）／MI_06 の子インターフェースを右クリック →「デバイスのアンインストール」。
4. 「このデバイスのドライバー ソフトウェアを削除する」にチェックを入れてアンインストールします。
5. メニューの「操作」→「ハードウェア変更のスキャン」（または USB ケーブルを抜き差し）を行います。
6. デバイスマネージャーで MI_04 / MI_06 が元の状態（ドライバー未インストール／問題コード 28）に戻り、MI_01 のオーディオ入力（DJI Wireless Mic Rx）が従来どおり表示されることを確認します。

## リポジトリ構成

```
crates/
  smb-core/      OS 非依存のドメイン層（安全許可リスト、TX 帰属、モード、イベント、ジェスチャー、機能マトリクス、設定、音量＋抑止ゲート）
  smb-dji/       DJI 読み取り専用プロトコル層（DUML v1/v2 パーサ、帰属エンジン、HID COL01 リーダー、WinUSB パッシブ Bulk、モックアダプタ）
  smb-skydive/   Skydive 連携（UI Automation による状態判定、起動ショートカット、SkydiveController、安全名前付きパイプ IPC、HelperBackedSkydiveUi）
  smb-skydive-helper/  Skydive 操作の極小ヘルパーの実装（`smb-app.exe --skydive-helper` に内蔵される裏方モード本体と、任意の単発 CLI `snapshot` / `invoke` / `serve-pipe`。直接依存は serde/serde_json/smb-core/smb-skydive のみ）
  smb-app/       Windows 11 トレイ常駐 GUI（ダッシュボード、設定保存、自動起動、ワーカー、音量＋抑止フック）
  smb-diag/      読み取り専用の診断 CLI
docs/            アーキテクチャ・安全・互換性・プロトコル資料
licenses/        依存クレートと参照プロジェクトのライセンス全文
```

## ドキュメント

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — クレート構成、6 段パイプライン、状態機械、Fail-Closed 帰属ルール、`ActionTarget` 拡張、`VolumeSuppressionGate`
- [docs/SAFETY.md](docs/SAFETY.md) — 非侵襲ポリシー、型レベル許可リスト、禁止コマンド一覧、WinUSB の影響範囲と復元、書き込み経路が無いことの検証方法
- [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) — 受け入れテスト表、RX 別・機能別の実機検証マトリクス、実機証拠ログの要約
- [docs/PROTOCOL_NOTES.md](docs/PROTOCOL_NOTES.md) — 読み取り専用プロトコル要点と参照元（許容ライセンスのみ）
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) — 参照プロジェクトと Rust 依存クレートのライセンス
- [SECURITY.md](SECURITY.md) — 脆弱性・ハードウェア安全性の報告ポリシー
- [CONTRIBUTING.md](CONTRIBUTING.md) — 開発手順・安全ルール・匿名診断レポートの添付ガイド
- [CHANGELOG.md](CHANGELOG.md) — 変更履歴

## ライセンス

本プロジェクトは [MIT License](LICENSE) です。参照したプロジェクトと依存クレートのライセンスは [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) を参照してください。

参照実装のうち **GPL-3.0 の `piedol/lavdeck` は参照・取得・流用していません**。参照したのは許容ライセンスの 3 プロジェクト（The Unlicense × 2、BSD-2-Clause × 1）と公開ドキュメントのみです。
