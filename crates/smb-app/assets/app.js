'use strict';
(() => {
  const $ = (id) => document.getElementById(id);
  const send = (type, extra) => window.ipc.postMessage(JSON.stringify({ type, ...extra }));
  let pressSeq = null;
  let logKey = '';
  // 名前を編集中のマイク（slot → 入力欄）。
  let editing = null;
  let lastTx = [];
  let cardsKey = '';
  // 聞き取りの自動停止: 上限時間の入力欄を開いているか、いまの値（分。null はオフ）。
  let limitOpen = false;
  let lastMax = null;
  // 最後に届いた内容（表示言語を替えたときに描き直す）。
  let lastModel = null;

  // --- 表示する文（日本語 / English） ---
  // 1 行に 1 項目: キー: ['日本語', 'English']。{0} {1} は差し込む値。
  // 画面の文はここだけに書く（index.html は data-i18n でキーを指す）。
  const TEXT = {
    'nav': ['画面の切り替え', 'Sections'],
    'tab.home': ['ホーム', 'Home'],
    'tab.settings': ['設定', 'Settings'],
    'tab.diagnostics': ['診断', 'Diagnostics'],
    'loading': ['読み込み中…', 'Loading…'],
    'about': ['{0} の説明', 'About {0}'],
    'dismiss': ['確認した', 'Dismiss'],
    'cancel': ['キャンセル', 'Cancel'],
    'save': ['保存', 'Save'],
    'stop': ['停止', 'Stop'],
    'quit': ['安全終了', 'Quit'],
    'unit.seconds': ['秒', 's'],
    'unit.minutes': ['分', 'min'],
    'hero.help': ['この状態の説明', 'About this status'],
    'hero.limit': ['自動停止まで {0}', 'Auto-stop in {0}'],
    'feedback.tag': ['最後に押したとき', 'Last press'],
    'row.rx': ['受信機', 'Receiver'],
    'row.rx.help': ['PC への USB 接続の状態です。\n標準ドライバーでは、無線リンクは確認できません。', 'USB connection to this PC.\nStandard drivers can\'t report the wireless link.'],
    'row.capture': ['Windows の音声入力', 'Windows audio input'],
    'row.skydive': ['Skydive', 'Skydive'],
    'row.dots': ['Dot', 'Dot'],
    'row.dots.help': ['ChatGPT アプリの音声入力です。\nアプリの起動中に使えます。', 'Dictation in the ChatGPT app.\nWorks while the app is open.'],
    'home.foot': ['Skydive Mic Bridge とは同時に使えません。使う前に終了してください。', 'Don\'t run this alongside Skydive Mic Bridge. Quit it first.'],
    'helper.connect': ['Skydive に接続…', 'Connect to Skydive…'],
    'helper.checking': ['確認中…', 'Checking…'],
    'helper.connected': ['接続済み', 'Connected'],
    'helper.failed': ['接続できませんでした', 'Couldn\'t connect'],
    'helper.none': ['未接続', 'Not connected'],
    'helper.help.connect': ['Skydive は管理者権限で動くため、UAC の承認が必要です。\n昇格するのは、ボタン操作用のヘルパーだけです。', 'Skydive runs as administrator, so UAC approval is needed.\nOnly a small button-pressing helper is elevated.'],
    'helper.help.connected': ['ボタン操作用のヘルパーで接続しています。\n切断すると、下ボタンで Skydive を操作できません。', 'Connected through a button-pressing helper.\nDisconnect to turn off lower-button control of Skydive.'],
    'helper.help.direct': ['Skydive を直接操作できます。\nUAC の承認は不要です。', 'Skydive is controlled directly.\nNo UAC approval needed.'],
    'helper.toast.enable': ['Windows の管理者確認が出ます。\n「はい」を選ぶと Skydive に接続します', 'Windows will ask for administrator approval.\nChoose Yes to connect to Skydive'],
    'helper.toast.disable': ['Skydive との接続を切ります', 'Disconnecting from Skydive'],
    'disconnect': ['切断', 'Disconnect'],
    'control.name': ['下ボタンで操作する', 'Use the lower button'],
    'control.help': ['最初からオンです。\n下ボタンで Skydive と Dot を開始・停止します。\nオフの間は、押しても何も操作しません。', 'On from the start.\nThe lower button starts and stops Skydive and Dot.\nWhile it is off, pressing it does nothing.'],
    'control.resume': ['オンにする', 'Turn on'],
    'control.card': ['下ボタンで操作する（{0}）', 'Use the lower button ({0})'],
    'card.name.placeholder': ['名前（空欄で既定名）', 'Name (blank for the default)'],
    'card.name.label': ['マイクの名前', 'Mic name'],
    'card.rename': ['名前を変更', 'Rename'],
    'card.rename.label': ['{0} の名前を変更', 'Rename {0}'],
    'card.register': ['登録…', 'Register…'],
    'card.register.label': ['このマイクを登録（{0}）', 'Register this mic ({0})'],
    'card.register.title': ['マイクを特定できていません', 'This mic can\'t be identified'],
    'card.register.body': ['このマイクの固有番号は確認できていません。\nいま接続している1台として登録しますか？\n\n・マイクが2台つながっていると、別のマイクの操作も同じ扱いになります。\n・受信機の再接続・2台目の接続・スリープ復帰で自動的に解除されます。', 'This mic\'s unique ID couldn\'t be confirmed.\nRegister it as the one mic connected right now?\n\n• If two mics are connected, presses on the other mic are treated the same way.\n• The registration is removed automatically when the receiver reconnects, a second mic connects, or the PC wakes from sleep.'],
    'card.register.ok': ['登録する', 'Register'],
    'card.clear': ['解除', 'Remove'],
    'card.clear.label': ['登録を解除（{0}）', 'Remove the registration ({0})'],
    'card.battery': ['電池', 'Battery'],
    'shortcut.set': ['設定する…', 'Set a shortcut…'],
    'press.title': ['下ボタン', 'Lower button'],
    'target.name': ['操作する対象', 'Controls'],
    'target.help': ['2択ビート: Skydive と Dot が順に光ります。\n選びたい方が光ったら、もう1回押します。\n押さずに待つと閉じます。\nSkydive のみ／Dot のみ: 押すたびに開始・停止します。', 'Two-beat picker: Skydive and Dot light up in turn.\nPress again to pick the lit one, or wait to cancel.\nSkydive only / Dot only: each press starts or stops it.'],
    'target.both': ['2択ビート（Skydive / Dot）', 'Two-beat picker (Skydive / Dot)'],
    'target.skydive': ['Skydive のみ', 'Skydive only'],
    'target.dots': ['Dot のみ', 'Dot only'],
    'order.name': ['順番', 'Order'],
    'beat.name': ['1ビートの長さ', 'Beat length'],
    'beat.help': ['それぞれが光る時間です（500〜2000 ms）。', 'How long each option stays lit (500–2000 ms).'],
    'undo.name': ['開始直後の取り消し', 'Cancel right after starting'],
    'undo.help': ['Dot の開始直後に押すと、送信せずに取り消します。\n受け付ける時間は 0〜5 秒です（0 でオフ）。\n過ぎてから押すと、通常どおり終了します。', 'Press right after Dot starts to cancel without sending.\nTime allowed: 0–5 s (0 = off).\nLater presses end Dot as usual.'],
    'preview.name': ['2択の表示テスト', 'Picker preview'],
    'preview.help': ['2択の案内を1回表示します。何も操作しません。', 'Shows the picker once without starting anything.'],
    'preview.button': ['表示テスト', 'Preview'],
    'overlay.title': ['画面の案内', 'On-screen prompt'],
    'overlay.style.name': ['表示スタイル', 'Style'],
    'overlay.style.help': ['アイコンのみ: アイコン本来の色で表示します。\n縦: 画面の左右の端に向いています。\n注意は、どのスタイルでも文字で出ます。', 'Icons keep their own colors.\nVertical suits the left or right screen edge.\nAlerts always appear as text.'],
    'overlay.style.labels': ['文字付き（横）', 'Names (horizontal)'],
    'overlay.style.icons': ['アイコンのみ（横）', 'Icons only (horizontal)'],
    'overlay.style.vertical': ['アイコンのみ（縦）', 'Icons only (vertical)'],
    'overlay.place.name': ['位置と大きさ', 'Position and size'],
    'overlay.place.help': ['ドラッグで移動、ホイールで拡大縮小します。\n大きさは 70〜200%（5% 刻み）。自動で保存します。\n約1分操作しないと、調整を終えます。\n調整中以外は、クリックもホイールも透過します。', 'Drag to move, scroll to resize.\n70–200% in 5% steps, saved automatically.\nEnds after about 1 min idle.\nOtherwise, clicks and scrolling pass through.'],
    'overlay.adjust': ['位置を調整', 'Adjust position'],
    'overlay.adjust.done': ['完了', 'Done'],
    'overlay.adjust.hint': ['表示中の案内は、ドラッグで移動、ホイールで大きさを変えられます。', 'Drag the prompt to move it. Turn the wheel over it to resize it.'],
    'overlay.place.reset': ['位置と大きさを戻す', 'Reset position and size'],
    'overlay.color.name': ['色', 'Colors'],
    'overlay.color.help': ['メインカラーです。文字や枠の色は自動で調整します。\n暗すぎる色は、同じ色合いで明るく補正します。', 'Main colors. Text and frame adapt automatically.\nColors that are too dark are lightened in the same hue.'],
    'overlay.color.skydive': ['Skydive の色', 'Skydive color'],
    'overlay.color.dots': ['Dot の色', 'Dot color'],
    'overlay.color.reset': ['既定の色に戻す', 'Reset colors'],
    'submit.name': ['話し終えたら', 'When you finish'],
    'submit.send': ['送信する', 'Send'],
    'submit.keep': ['送信しない（入力欄に残す）', 'Don\'t send (keep the text)'],
    'delay.name': ['停止から送信までの待ち時間', 'Pause between stop and send'],
    'delay.help': ['停止から送信までの待ち時間です（0〜1500 ms）。\n「停止」と「送信」が別ボタンのときに使います。', 'Delay from Stop to Send (0–1500 ms).\nUsed when ChatGPT shows them as separate buttons.'],
    'dotslimit.name': ['自動停止', 'Auto-stop'],
    'dotslimit.help': ['この時間が過ぎると、送信せずに停止します（1〜60 分）。', 'Stops Dot after this time, without sending (1–60 min).'],
    'skydive.state': ['Skydive の状態: {0}', 'Skydive: {0}'],
    'shortcut.name': ['起動ショートカット', 'Launch shortcut'],
    'shortcut.help': ['Skydive が画面にないときに送るキーです。\n枠をクリックし、同時押しで記録します。\n未設定（×）なら何も送りません。', 'Keys sent when Skydive isn\'t on screen.\nClick the box, then press a combination.\nNothing is sent if cleared (×).'],
    'shortcut.default': ['既定', 'Default'],
    'shortcut.default.title': ['既定のキー（{0}）に戻す', 'Restore the default ({0})'],
    'shortcut.clear': ['クリア', 'Clear'],
    'shortcut.clear.title': ['クリア（未設定にする）', 'Clear (no shortcut)'],
    'shortcut.unset': ['未設定', 'Not set'],
    'shortcut.label': ['起動ショートカット: {0}。押すとキーの記録を始めます', 'Launch shortcut: {0}. Press to record keys'],
    'shortcut.waiting': ['キーを入力…', 'Press keys…'],
    'shortcut.prompt': ['キーを同時に押してください（Esc でキャンセル）', 'Press the keys together (Esc to cancel)'],
    'shortcut.invalid': ['このキーは使えません。英数字・F1〜F24・Space・矢印キーなどと組み合わせてください', 'That key can\'t be used. Use a modifier with a letter, digit, F1–F24, Space or arrow key'],
    'shortcut.nomodifier': ['Ctrl / Alt / Shift / Win のいずれかと組み合わせて押してください', 'Hold Ctrl, Alt, Shift or Win together with the key'],
    'shortcut.interrupted': ['記録を中止しました。Windows が使うキーは「既定」で設定できます', 'Recording stopped. For key combinations that Windows reserves, use Default'],
    'shortcut.toast.set': ['起動ショートカットを {0} にします', 'Launch shortcut set to {0}'],
    'shortcut.toast.cleared': ['起動ショートカットを解除します', 'Launch shortcut cleared'],
    'smart.name': ['作業中の1回押しで停止', 'Press once to stop a task'],
    'smart.help': ['Skydive の作業中に1回押すと、その作業を停止します。', 'One press while Skydive is working stops the task.'],
    'limit.name': ['聞き取りの自動停止', 'Auto-stop listening'],
    'limit.help': ['指定した時間で Skydive の聞き取りを止めます。\n対象は、このアプリで始めた聞き取りだけです。\n1〜1440 分。オフにもできます。', 'Stops Skydive listening after the set time.\nOnly applies to listening started by this app.\n1–1440 min, or off.'],
    'limit.select': ['聞き取りを止めるまでの時間', 'Time until listening stops'],
    'limit.minutes': ['上限時間（分）', 'Time limit in minutes'],
    'limit.option': ['{0}分後', 'After {0} min'],
    'limit.off': ['オフ', 'Off'],
    'limit.custom': ['時間を指定…', 'Custom…'],
    'limit.invalid': ['上限時間は 1〜1440 の整数（分）で入力してください', 'Enter a whole number of minutes from 1 to 1440'],
    'app.title': ['アプリ', 'App'],
    'language.name': ['言語（Language）', 'Language (言語)'],
    'language.auto': ['自動（Windows に合わせる）', 'Automatic (match Windows)'],
    'autostart.name': ['ログイン時に自動起動', 'Start with Windows'],
    'autostart.help': ['初期設定はオフです。\n登録先は HKCU\\…\\Run だけです。', 'Off by default.\nOnly adds an entry under HKCU\\…\\Run.'],
    'foot.nochange': ['Windows のドライバーとオーディオ設定、DJI 機器の設定は変更しません。', 'This app never changes Windows drivers, DJI device settings or Windows audio settings.'],
    'foot.volume': ['下ボタンで操作できる間は、下ボタンが出す「音量を上げる」を自動で止めます（キーボードなどの音量キーはそのまま使えます）。', 'While the lower button is in use, the volume-up signal it sends is blocked automatically. The volume keys on your keyboard keep working.'],
    'dryrun.name': ['Dry-Run（お試しモード）', 'Dry run (test mode)'],
    'dryrun.help': ['状態の読み取りとログ記録だけを行います。\nSkydive も Dot も操作しません。', 'Reads state and writes the log only.\nNever controls Skydive or Dot.'],
    'detection.title': ['検出', 'Detection'],
    'detection.audio': ['音声経路の説明', 'About the audio path'],
    'micuse.name': ['マイクの使用', 'Microphone use'],
    'micuse.help': ['Skydive がマイクを使っているかを示します。\nWindows の音声セッションで判定します。', 'Shows whether Skydive is using the mic.\nBased on Windows audio sessions.'],
    'micuse.active': ['使用中', 'In use'],
    'micuse.active.label': ['いま Skydive がマイクを使っています', 'Skydive is using the microphone now'],
    'micuse.idle': ['未使用', 'Not in use'],
    'micuse.idle.label': ['いま Skydive はマイクを使っていません', 'Skydive isn\'t using the microphone'],
    'micuse.unknown': ['未確認', 'Unverified'],
    'micuse.unknown.label': ['マイクの使用状態は未確認です', 'Microphone use is unverified'],
    'audiopath.name': ['受信機の音声経路', 'Receiver audio path'],
    'caps.name': ['機能の確認状態', 'Verified features'],
    'caps.count': ['{0} / {1} 件を確認済み', '{0} of {1} verified'],
    'winusb.summary': ['任意: WinUSB を使う場合の手順', 'Optional: if you use WinUSB'],
    'winusb.intro': ['WinUSB はシリアルと電池の取得に使います。\nこのアプリはドライバーを変更しません。\nバインドする対象は、子インターフェース MI_04（モバイル RX は MI_06）だけです。\n音声の MI_01 と複合デバイス全体は変更しないでください。\nバインド後の動作は、実機では未確認です。', 'WinUSB is used to read the serial number and the battery level.\nThis app never changes drivers.\nIf you bind it yourself, bind only the child interface MI_04 (MI_06 on the mobile receiver).\nDon\'t change the audio interface MI_01 or the composite device.\nBehavior after binding hasn\'t been verified on real hardware.'],
    'winusb.undo': ['元に戻す手順:', 'To undo it:'],
    'winusb.step1': ['このアプリを「安全終了」し、自動起動がオフであることを確認します。', 'Quit this app and make sure Start with Windows is off.'],
    'winusb.step2': ['デバイス マネージャーを開きます（Win + X）。', 'Open Device Manager (Win + X).'],
    'winusb.step3': ['ハードウェア ID に VID_2CA3 を含む MI_04 / MI_06 を右クリックし、「デバイスのアンインストール」を選びます。', 'Right-click MI_04 / MI_06 (hardware ID contains VID_2CA3) and choose Uninstall device.'],
    'winusb.step4': ['「このデバイスのドライバーを削除しようとしました」にチェックを入れて実行します。', 'Select "Attempt to remove the driver for this device" and confirm.'],
    'winusb.step5': ['「ハードウェア変更のスキャン」を行うか、USB を抜き差しします。', 'Choose Scan for hardware changes, or unplug and reconnect the USB cable.'],
    'winusb.step6': ['MI_04 / MI_06 が元に戻り、DJI のオーディオ入力が表示されることを確認します。', 'Check that MI_04 / MI_06 is back to its original state and the DJI audio input appears.'],
    'log.title': ['ログ', 'Log'],
    'log.copy': ['匿名ログをコピー', 'Copy anonymized log'],
    'log.export': ['診断 JSON を保存', 'Save diagnostic JSON'],
    'log.export.toast': ['診断レポートを保存します。保存先はログに表示されます', 'Saving the diagnostic report. The log shows where it was saved'],
    'about.config': ['設定: {0}', 'Settings file: {0}'],
  };
  let lang = document.documentElement.lang === 'en' ? 'en' : 'ja';
  const t = (key, ...args) => {
    const pair = TEXT[key];
    const text = pair ? pair[lang === 'en' ? 1 : 0] : key;
    return text.replace(/\{(\d)\}/g, (_, index) => String(args[Number(index)] ?? ''));
  };

  // 文字列は必ず textContent で入れる（機器名・TX 名を HTML として解釈しない）。
  const el = (tag, props = {}, ...children) => {
    const node = document.createElement(tag);
    Object.assign(node, props);
    node.append(...children);
    return node;
  };

  // 折り返しの単位を決めて文字を入れる。文字そのものは変えない（textContent は text のまま）。
  // chunk: 1 文、または文末の（補足）。入りきらないときは、まずこの境目で折り返す。
  // keep: 「…」・数値と単位・英字に続く助詞。途中では切らない。
  // item: 「・」「•」の箇条。2 行目以降を字下げする。
  const KEEP = {
    ja: /「[^」]{1,16}」[はがをにのもでと]?|[0-9][0-9,.]*(?:〜[0-9][0-9,.]*)? ?(?:ms|%|秒|分|台|回|件|文字)|[A-Za-z0-9_+.\/]{1,24} (?:から|まで|のみ|では|には|[はがをにのもでとや])(?![ぁ-ん])/g,
    en: /"[^"]{1,30}"[.,:;)]?|\(?[0-9][0-9,.]*(?:[–-][0-9][0-9,.]*)?%?(?: (?:ms|min|s)\b)?[.,;)]*|[A-Za-z0-9]{1,16}(?:-[A-Za-z0-9]{1,16})+[.,:;)]*/g,
  };
  const EDGE = {
    ja: /(?<=。)(?!$|[^（]*）)|(?=（[^（）]{6,}）。?$)|(?=（[^（）]{6,}）。)|(?<=: )(?=[A-Z]+\\)/,
    en: /(?<=[.!?]["”)]?) (?=\S)| (?=\([^()]{8,}\)[.,]?(?: |$))|(?<=:) (?=[A-Z]+\\)/,
  };
  const flow = (node, text) => {
    const parts = [];
    String(text).split('\n').forEach((line, index) => {
      if (index) parts.push('\n');
      const item = /^[・•]/.test(line);
      const chunks = item ? [line] : line.split(EDGE[lang]);
      chunks.forEach((chunk, at) => {
        if (!chunk) return;
        if (at && lang === 'en') parts.push(' ');
        const span = el('span', { className: item ? 'chunk item' : chunks.length > 1 ? 'chunk' : '' });
        let end = 0;
        for (const hit of chunk.matchAll(KEEP[lang])) {
          span.append(chunk.slice(end, hit.index), el('span', { className: 'keep', textContent: hit[0] }));
          end = hit.index + hit[0].length;
        }
        span.append(chunk.slice(end));
        parts.push(span);
      });
    });
    node.replaceChildren(...parts);
  };

  const setBadge = (node, badge, extra = '') => {
    node.className = `badge ${badge.tone} ${extra}`;
    if (node.textContent !== badge.text) node.textContent = badge.text;
    node.title = badge.hint || '';
  };

  // --- 「?」の説明 ---
  // 説明は行に書かず、「?」に重ねたとき・フォーカスしたときだけ小さな吹き出しで出す。
  // 文は data-help 属性（textContent で表示する。HTML としては解釈しない）。
  const pop = $('help-pop');
  let helpOwner = null;
  const hideHelp = () => {
    if (helpOwner) helpOwner.removeAttribute('aria-describedby');
    helpOwner = null;
    pop.hidden = true;
  };
  const showHelp = (button) => {
    const text = button.dataset.help;
    if (!text) return;
    if (helpOwner && helpOwner !== button) helpOwner.removeAttribute('aria-describedby');
    helpOwner = button;
    button.setAttribute('aria-describedby', 'help-pop');
    flow(pop, text);
    pop.hidden = false;
    // 前に出した位置（右端など）で幅が狭まらないよう、左に寄せてから大きさを測る。
    pop.style.left = '0px';
    // 「?」の下に出す。下に入りきらなければ上に、左右は画面の内側に収める。
    const margin = 8;
    const anchor = button.getBoundingClientRect();
    const box = pop.getBoundingClientRect();
    const left = Math.min(Math.max(margin, anchor.left + anchor.width / 2 - box.width / 2), window.innerWidth - box.width - margin);
    const below = anchor.bottom + 6;
    const top = below + box.height + margin <= window.innerHeight ? below : Math.max(margin, anchor.top - box.height - 6);
    pop.style.left = `${Math.round(left)}px`;
    pop.style.top = `${Math.round(top)}px`;
  };
  // 説明の文は「。」で終えて揃える（届いた文が句点・省略記号で終わっていなければ足す）。
  // 1 行が 1 文の箇条になっているものは、それぞれの行末に付ける。
  const withPeriod = (line) => {
    const trimmed = line.replace(/\s+$/, '');
    if (!trimmed) return '';
    if (/^[・•]|^\\\\|^[A-Z]+\\/.test(trimmed)) return trimmed;
    return /[。．.！!？?…:：]$/.test(trimmed) ? trimmed : `${trimmed}${lang === 'en' ? '.' : '。'}`;
  };
  const helpText = (text) => String(text || '').replace(/\s+$/, '').split('\n').map(withPeriod).join('\n');
  // 説明の文を入れる。文がなければ「?」ごと隠す。開いている最中なら中身も更新する。
  const setHelp = (id, text) => {
    const button = $(id);
    const help = helpText(text);
    if ((button.dataset.help || '') !== help) button.dataset.help = help;
    button.hidden = !help;
    if (helpOwner === button) {
      if (help) flow(pop, help);
      else hideHelp();
    }
  };
  const helpOf = (event) => (event.target instanceof Element ? event.target.closest('.help') : null);
  document.addEventListener('mouseover', (event) => { const button = helpOf(event); if (button) showHelp(button); });
  document.addEventListener('mouseout', (event) => { if (helpOf(event) && helpOf(event) !== document.activeElement) hideHelp(); });
  document.addEventListener('focusin', (event) => { const button = helpOf(event); if (button) showHelp(button); else hideHelp(); });
  document.addEventListener('focusout', (event) => { if (helpOf(event)) hideHelp(); });
  document.addEventListener('keydown', (event) => { if (event.key === 'Escape') hideHelp(); });
  // 窓の大きさが変わったら、開いている説明を「?」の位置に合わせ直す。
  window.addEventListener('resize', () => { if (helpOwner) showHelp(helpOwner); });
  // 「?」はラベルの中にあるので、押してもスイッチを切り替えない（説明を出すだけ）。
  document.addEventListener('click', (event) => {
    const button = helpOf(event);
    if (!button) return;
    event.preventDefault();
    showHelp(button);
  });

  const clock = (seconds) => `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;

  let confirmAction = null;
  const ask = (title, body, ok, action) => {
    $('confirm-title').textContent = title;
    flow($('confirm-body'), body);
    $('confirm-ok').textContent = ok;
    confirmAction = action;
    $('confirm').returnValue = '';
    $('confirm').showModal();
  };
  $('confirm').onclose = () => {
    if ($('confirm').returnValue === 'ok' && confirmAction) confirmAction();
    confirmAction = null;
  };

  const nameEditor = (tx) => {
    const input = el('input', { type: 'text', value: tx.user_name, maxLength: 32, placeholder: t('card.name.placeholder') });
    input.setAttribute('aria-label', t('card.name.label'));
    const finish = (save) => {
      if (editing !== tx.slot) return;
      editing = null;
      if (save && input.value.trim() !== tx.user_name) send('set_tx_name', { slot: tx.slot, name: input.value });
      renderCards(lastTx);
    };
    input.onkeydown = (event) => {
      if (event.isComposing) return;
      if (event.key === 'Enter') finish(true);
      if (event.key === 'Escape') finish(false);
    };
    input.onblur = () => finish(true);
    return input;
  };

  const helpButton = (label, text) => {
    const button = el('button', { type: 'button', className: 'help', textContent: '?' });
    button.setAttribute('aria-label', t('about', label));
    button.dataset.help = helpText(text);
    return button;
  };

  // マイク 1 台のカードは 2 行: 名前と登録、その下に操作のスイッチ。
  const txCard = (tx) => {
    const head = el('div', { className: 'row tx-head' });
    const title = el('span', { className: 'row-label' }, el('span', { className: 'led on' }));
    head.append(title);
    if (editing === tx.slot) {
      title.append(nameEditor(tx));
    } else {
      title.append(el('span', { className: 'tx-name', textContent: tx.name }));
      // ゲージ生値は向きが未確認のため、残量の段階表示にはしない（説明の中に文字で出す）。
      if (tx.battery) title.append(helpButton(t('card.battery'), tx.battery.text || tx.battery.label));
      if (tx.can_rename) {
        const edit = el('button', {
          type: 'button', className: 'link', textContent: t('card.rename'),
          onclick: () => {
            editing = tx.slot;
            renderCards(lastTx);
            const input = $('cards').querySelector('input[type="text"]');
            input.focus();
            input.select();
          },
        });
        edit.setAttribute('aria-label', t('card.rename.label', tx.name));
        title.append(edit);
      }
    }

    const badge = el('span');
    setBadge(badge, tx.badge, 'dot');
    const actions = el('span', { className: 'row-value' }, badge);
    if (tx.can_register) {
      actions.append(el('button', {
        type: 'button', className: 'btn', textContent: t('card.register'), ariaLabel: t('card.register.label', tx.name),
        onclick: () => {
          if (!tx.register_needs_confirm) return send('register_tx', { slot: tx.slot, confirmed: true });
          ask(t('card.register.title'), t('card.register.body'), t('card.register.ok'),
            () => send('register_tx', { slot: tx.slot, confirmed: true }));
        },
      }));
    }
    if (tx.can_clear) {
      actions.append(el('button', { type: 'button', className: 'link', textContent: t('card.clear'), ariaLabel: t('card.clear.label', tx.name), onclick: () => send('clear_tx', { slot: tx.slot }) }));
    }
    head.append(actions);

    const input = el('input', { type: 'checkbox', className: 'switch', checked: tx.mode === 'skydive', disabled: !tx.can_mode });
    input.setAttribute('role', 'switch');
    input.setAttribute('aria-label', t('control.card', tx.name));
    input.onchange = () => {
      const mode = input.checked ? 'skydive' : 'normal';
      input.checked = !input.checked;
      send('set_tx_mode', { slot: tx.slot, mode });
    };
    const controlLabel = el('span', { className: 'row-label', textContent: t('control.name') });
    if (tx.mode_reason) controlLabel.append(helpButton(t('control.name'), tx.mode_reason));
    const control = el('label', { className: 'row' }, controlLabel, input);
    return el('article', { className: 'group tx' }, head, control);
  };

  function renderCards(list) {
    lastTx = list;
    // 内容が同じなら作り直さない（キーボードのフォーカスを保つ）。
    const key = JSON.stringify([list, editing, lang]);
    if (key === cardsKey) return;
    cardsKey = key;
    // 名前の入力中は作り直さない（対象がなくなった場合を除く）。
    if (editing !== null && list.some((tx) => tx.slot === editing) && $('cards').querySelector('input[type="text"]')) return;
    if (editing !== null && !list.some((tx) => tx.slot === editing)) editing = null;
    $('cards').replaceChildren(...list.map(txCard));
    $('cards').hidden = list.length === 0;
  }

  const flash = (node) => {
    node.classList.remove('flash');
    void node.offsetWidth;
    node.classList.add('flash');
  };

  // --- 起動ショートカットの記録（押したキーをそのまま保存する） ---
  // e.code（物理キー）で判定するため、IME や Shift による記号化に左右されない。
  const NAMED_KEYS = {
    Space: 'Space', Enter: 'Enter', NumpadEnter: 'Enter', Tab: 'Tab', Escape: 'Escape', Backspace: 'Backspace',
    Delete: 'Delete', Insert: 'Insert', Home: 'Home', End: 'End', PageUp: 'PageUp', PageDown: 'PageDown',
    ArrowUp: 'Up', ArrowDown: 'Down', ArrowLeft: 'Left', ArrowRight: 'Right',
  };
  const keyName = (code) => {
    const match = /^(?:Key([A-Z])|Digit([0-9])|(F(?:[1-9]|1[0-9]|2[0-4])))$/.exec(code);
    if (match) return match[1] || match[2] || match[3];
    return Object.hasOwn(NAMED_KEYS, code) ? NAMED_KEYS[code] : null;
  };
  const modifiers = (event) =>
    [['Ctrl', event.ctrlKey], ['Alt', event.altKey], ['Shift', event.shiftKey], ['Win', event.metaKey]]
      .filter(([, down]) => down)
      .map(([name]) => name);
  const IS_MODIFIER = /^(Control|Alt|Shift|Meta|OS)(Left|Right)?$/;

  let savedShortcut = '';
  let defaultShortcut = '';
  let recording = null;
  let selectorSettings = {
    target: 'both', undo_ms: 1500,
    order: 'skydive_first', beat_ms: 900,
    dots_submit_key: 'enter', dots_submit_delay_ms: 400, dots_max_minutes: 5,
  };
  const saveSelector = (changes) => {
    selectorSettings = { ...selectorSettings, ...changes };
    send('set_selector_settings', { settings: selectorSettings });
  };
  // 記録を確定したキー。離したときにボタンが反応して記録が再開しないようにする。
  let swallow = null;

  const showKeys = (parts, empty) => {
    const nodes = [];
    for (const part of parts) {
      if (nodes.length) nodes.push('+');
      nodes.push(el('kbd', { textContent: part }));
    }
    $('recorder').replaceChildren(...(nodes.length ? nodes : [empty]));
  };
  const hint = (text, problem = false) => {
    const node = $('recorder-hint');
    flow(node, text);
    node.classList.toggle('problem', problem);
  };
  const showSaved = () => {
    showKeys(savedShortcut ? savedShortcut.split('+') : [], t('shortcut.unset'));
    $('recorder').setAttribute('aria-label', t('shortcut.label', savedShortcut || t('shortcut.unset')));
  };
  const stopRecording = (message = '', problem = false) => {
    recording = null;
    $('recorder').classList.remove('recording');
    showSaved();
    hint(message, problem);
  };
  const startRecording = (target) => {
    recording = target;
    $(target).classList.add('recording');
    $(target).focus();
    showKeys([], t('shortcut.waiting'));
    hint(t('shortcut.prompt'));
  };
  const saveShortcut = (shortcut) => {
    send('set_shortcut', { shortcut });
    toast(shortcut ? t('shortcut.toast.set', shortcut) : t('shortcut.toast.cleared'));
  };

  const onRecorderKey = (event) => {
    if (!recording) {
      if (event.code === swallow) {
        event.preventDefault();
        event.stopPropagation();
        if (event.type === 'keyup') swallow = null;
      }
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    const held = modifiers(event);
    if (event.type === 'keyup' || IS_MODIFIER.test(event.code)) {
      showKeys(held, t('shortcut.waiting'));
      return;
    }
    if (event.repeat) return;
    swallow = event.code;
    if (event.code === 'Escape' && held.length === 0) return stopRecording();
    const key = keyName(event.code);
    if (!key) return hint(t('shortcut.invalid'), true);
    if (held.length === 0) return hint(t('shortcut.nomodifier'), true);
    const shortcut = [...held, key].join('+');
    savedShortcut = shortcut;
    stopRecording();
    saveShortcut(shortcut);
  };
  window.addEventListener('keydown', onRecorderKey, true);
  window.addEventListener('keyup', onRecorderKey, true);
  window.addEventListener('blur', () => { if (recording) stopRecording(t('shortcut.interrupted'), true); });

  function renderLog(lines) {
    const key = JSON.stringify([lines.length, lines[0], lines[lines.length - 1]]);
    if (key === logKey) return;
    logKey = key;
    const log = $('log');
    log.replaceChildren(...lines.map((l) => el('div', { className: l.warning ? 'entry w' : 'entry' },
      el('span', { className: 'time', textContent: l.time }),
      el('span', { className: 'level', textContent: l.level }),
      el('span', { textContent: l.message }))));
    log.scrollTop = log.scrollHeight;
  }

  // 同じ内容の読み上げを繰り返さないよう、変化したときだけ書き換える。
  const FLOWED = new Set(['next-press', 'feedback-text']);
  const setText = (id, text) => {
    if ($(id).textContent !== text) (FLOWED.has(id) ? flow($(id), text) : $(id).textContent = text);
  };

  function renderHero(next) {
    const status = next.status;
    const hero = $('hero');
    hero.dataset.state = status.key;
    // 状態色は CSS 側の対応表で決める（<html data-state> を見る）。
    document.documentElement.dataset.state = status.key;
    // 1 行目は「いまどうなっているか」、2 行目は「いま下ボタンを押すとどうなるか／
    // 次に何をすればよいか」。することがある状態では、右にそのボタンを 1 つだけ出す。
    setText('headline', status.headline);
    setText('next-press', status.next_press);
    const remaining = next.listening.remaining_s;
    $('limit').hidden = remaining === null;
    if (remaining !== null) setText('limit', t('hero.limit', clock(remaining)));
    $('hero-shortcut').hidden = status.attention !== 'configure_shortcut';
    $('hero-dismiss').hidden = !status.can_dismiss;
    // 「下ボタンで操作する」は最初からオンで、スイッチは設定にある。ユーザーがオフにしている間だけ、
    // ホームから戻せるようにここへボタンを出す（マイクごとのカードがあるときは、カードのスイッチで操作する）。
    // 先にすることがある状態（接続・ショートカットの設定・停止を確認できなかった赤い警告）では出さない。
    const control = next.button_control;
    $('hero-resume').hidden = !(control.available && !control.enabled
      && next.tx.length === 0 && !status.attention && !status.can_dismiss);
    // Skydive が管理者権限で動いていて操作できないときは、接続のボタンを出す
    // （押すと Windows の管理者確認が出て、ボタン操作用の小さなヘルパーにつながる）。
    const helperBusy = next.skydive_helper.status === 'starting';
    const needConnect = status.attention === 'allow_skydive_control';
    const connect = $('hero-enable-helper');
    connect.hidden = !needConnect;
    connect.disabled = helperBusy;
    setText('hero-enable-helper', helperBusy ? t('helper.checking') : t('helper.connect'));
    setHelp('status-help', needConnect ? t('helper.help.connect') : '');
  }

  function renderSkydiveMic(active) {
    // Windows の音声セッションで確かめたマイクの使用状態。取得できていないときは「未確認」。
    const mic = $('sky-mic');
    const [micClass, key] = active === true
      ? ['badge dot accent', 'micuse.active']
      : active === false
        ? ['badge', 'micuse.idle']
        : ['badge', 'micuse.unknown'];
    mic.className = micClass;
    mic.textContent = t(key);
    mic.setAttribute('aria-label', t(`${key}.label`));
  }

  // Skydive の行。ホームの 1 行に、接続の状態（接続済み・未接続など）、Skydive の状態、
  // 「停止」、接続のボタン（「Skydive に接続…」または「切断」）を並べる。
  // 接続も切断もホームから行う（設定には置かない）。
  function renderSkydive(next) {
    const sky = next.skydive;
    const helper = next.skydive_helper;
    const busy = helper.status === 'starting';
    const connected = helper.status === 'connected';
    const direct = !busy && !connected && !next.skydive_permission_required && ['idle', 'listening', 'task_running'].includes(sky.key);
    const linked = connected || direct;
    const [tone, text] = linked
      ? ['ok', t('helper.connected')]
      : busy
        ? ['accent', t('helper.checking')]
        : helper.status === 'error'
          ? ['danger', t('helper.failed')]
          : ['muted', t('helper.none')];
    const link = $('sky-helper');
    link.className = `badge dot ${tone}`;
    setText('sky-helper', text);
    // 状態を読めているときは状態も出す。読めない理由が「まだつながっていない」ときは、
    // 接続の状態だけを出す（同じことを 2 つ並べない）。
    const needsLink = !linked && (busy || next.skydive_permission_required || helper.status === 'error');
    const state = $('sky-state');
    state.hidden = needsLink;
    setBadge(state, sky, 'dot');
    $('stop-task').hidden = !sky.active;
    // 1 行に入りきらない幅のとき（fitSkydiveRow）に隠す方。つながっていれば「接続済み」
    //（「切断」と状態から分かる）、つながっていなければ Skydive の状態（「?」の中にも出す）。
    link.classList.toggle('spare', linked);
    state.classList.toggle('spare', !linked);

    // 「?」の中は短く: 確認中はその旨だけ。それ以外は、行から落とした状態、未接続ならその旨、
    // そして状態を読めない理由（接続の問題でないとき）か、接続のしくみのどちらか 1 つ。
    const linkHelp = direct ? t('helper.help.direct') : connected ? t('helper.help.connected') : t('helper.help.connect');
    const stateLine = !linked && !needsLink ? t('skydive.state', sky.text) : '';
    const cause = sky.key === 'unknown' && !next.skydive_permission_required ? sky.last || '' : '';
    const detail = busy ? [helper.detail_ja] : [stateLine, linked ? '' : helper.detail_ja, cause || linkHelp];
    setHelp('sky-detail', detail.filter(Boolean).join('\n'));

    // 「Skydive に接続…」は、つながっていないときに出す。上の状態カードに同じボタンが
    // 出ているときは、行には出さない（同じボタンを 2 つ並べない）。
    // 青いボタンは画面に 1 つまで: 状態カードに青いボタンがあれば、こちらは白にする。
    // 「切断」は、ヘルパーを通じてつながっているときだけ出す。
    const enable = $('enable-helper');
    enable.hidden = busy || linked || !$('hero-enable-helper').hidden;
    enable.classList.toggle('primary', next.skydive_permission_required && !heroHasPrimary());
    setText('enable-helper', t('helper.connect'));
    $('disable-helper').hidden = !connected;
  }

  // Skydive の行は 1 行に収める。入りきらない幅のときは、なくても分かる方（.spare）を隠す。
  function fitSkydiveRow() {
    const row = $('sky-row');
    row.dataset.tight = '0';
    if (row.offsetParent === null) return;
    const oneLine = parseFloat(getComputedStyle(row).minHeight) + 12;
    if (row.offsetHeight > oneLine) row.dataset.tight = '1';
  }

  const heroHasPrimary = () => ['hero-enable-helper', 'hero-shortcut', 'hero-resume'].some((id) => !$(id).hidden);

  // 設定の「下ボタンで操作する」。前もって行う手順は無く、受信機は最初からオン。
  // マイクごとのカードがあるときは、そちらのスイッチで操作する（同じものを 2 つ出さない）。
  // 受信機が 1 台に決まらない間（未接続・複数）は切り替えられないので、スイッチを押せなくする。
  function renderControl(control, cards) {
    $('control-row').hidden = cards.length > 0;
    $('control').checked = control.enabled;
    $('control').disabled = !control.available || cards.length > 0;
  }

  // --- 表示言語 ---
  // data-i18n: 文、data-i18n-label: aria-label、data-i18n-title: title、
  // data-i18n-help: 「?」の説明、data-i18n-about: 「（その項目）の説明」という aria-label。
  function applyLanguage(next) {
    lang = next === 'en' ? 'en' : 'ja';
    document.documentElement.lang = lang;
    for (const node of document.querySelectorAll('[data-i18n]')) (node.matches('p, li') ? flow : (n, s) => { n.textContent = s; })(node, t(node.dataset.i18n));
    for (const node of document.querySelectorAll('[data-i18n-label]')) node.setAttribute('aria-label', t(node.dataset.i18nLabel));
    for (const node of document.querySelectorAll('[data-i18n-title]')) node.title = t(node.dataset.i18nTitle);
    for (const node of document.querySelectorAll('[data-i18n-about]')) node.setAttribute('aria-label', t('about', t(node.dataset.i18nAbout)));
    for (const node of document.querySelectorAll('[data-i18n-help]')) node.dataset.help = helpText(t(node.dataset.i18nHelp));
    hideHelp();
    renderOverlayAdjust();
    if (recording) stopRecording();
    else showSaved();
    cardsKey = '';
    $('limit-select').dataset.key = '';
  }

  // 下ボタンの対象: 'both'（2択ビート）/ 'skydive' / 'dots'。知らない値は 2択ビートとして扱う。
  const buttonTarget = (settings) => (['skydive', 'dots'].includes(settings.target) ? settings.target : 'both');

  function renderSelectorSettings(settings) {
    selectorSettings = settings;
    const target = buttonTarget(settings);
    $('selector-target').value = target;
    // 順番・1ビートの長さ・表示テストは、2択ビートのときだけ出す。
    for (const row of document.querySelectorAll('[data-target]')) row.hidden = row.dataset.target !== target;
    $('selector-order').value = settings.order === 'dots_first' ? 'dots_first' : 'skydive_first';
    // ホームの Dot の行は、下ボタンが Skydive だけを操作するときは出さない。
    // 設定の「画面の案内」と「Dot」は、どの対象でも出したままにする（あとで戻したときのために変えられる）。
    $('dots-row').hidden = target === 'skydive';
    const fill = (id, value) => { if (document.activeElement !== $(id)) $(id).value = value; };
    fill('selector-beat', settings.beat_ms);
    fill('selector-undo', settings.undo_ms / 1000);
    fill('dots-delay', settings.dots_submit_delay_ms);
    fill('dots-limit', settings.dots_max_minutes);
    $('dots-submit').value = settings.dots_submit_key === 'none' ? 'none' : 'enter';
  }

  // 画面の案内（オーバーレイ）の見た目。位置はドラッグでだけ変わるので、ここには欄がない。
  let overlayAdjust = false;
  const overlayColors = { skydive: 'overlay-color-skydive', dots: 'overlay-color-dots' };
  // 色を選べるのは「文字付き（横）」だけ。アイコンのみのスタイルは、アイコン本来の色で表示する。
  const renderOverlayColorRow = () => { $('overlay-color-row').hidden = $('overlay-style').value !== 'labels'; };
  function renderOverlay(overlay) {
    if (!overlay) return;
    $('overlay-style').value = ['labels', 'icons_vertical'].includes(overlay.style) ? overlay.style : 'icons';
    renderOverlayColorRow();
    // 色を選んでいる最中の欄は書き換えない。
    for (const [side, id] of Object.entries(overlayColors)) {
      if (document.activeElement !== $(id)) $(id).value = overlay[`${side}_color`];
    }
  }
  function renderOverlayAdjust() {
    $('overlay-adjust').textContent = t(overlayAdjust ? 'overlay.adjust.done' : 'overlay.adjust');
    $('overlay-adjust').classList.toggle('primary', overlayAdjust);
    $('overlay-hint').textContent = overlayAdjust ? t('overlay.adjust.hint') : '';
  }
  // アプリ側から: 案内をドラッグできる状態になった・終わった。
  function overlayAdjusting(on) {
    overlayAdjust = !!on;
    renderOverlayAdjust();
  }
  // 見た目を変えたら、その場で確かめられるように案内を出す（位置の調整と同じ表示）。
  const showOverlay = () => { if (!overlayAdjust) send('adjust_overlay', { enabled: true }); };

  function update(next) {
    if (!next) return;
    lastModel = next;
    if (next.lang && next.lang !== lang) applyLanguage(next.lang);
    setBadge($('rx'), next.rx, 'dot');
    setBadge($('rx-capture'), next.rx_capture, 'dot');
    setBadge($('dots-state'), next.dots, 'dot');
    $('audio-row').hidden = !next.audio;
    if (next.audio) setBadge($('audio'), next.audio);
    setHelp('audio-note', next.audio_note);

    renderHero(next);
    // 赤の状態ではヒーローに同じ内容が出るため、帯は重ねない。
    $('guard').hidden = !next.guard || next.status.can_dismiss;
    flow($('guard-text'), next.guard || '');

    $('feedback').hidden = !next.feedback;
    if (next.feedback) {
      $('feedback').dataset.kind = next.feedback.kind;
      setText('feedback-text', next.feedback.message);
    }

    renderCards(next.tx);
    renderControl(next.button_control, next.tx);
    $('note').hidden = !next.note;
    flow($('note'), next.note || '');

    renderSkydive(next);
    renderSkydiveMic(next.skydive_mic_active);

    const s = next.settings;
    renderSelectorSettings(next.selector_settings);
    renderOverlay(next.overlay);
    $('language').value = next.language || 'auto';
    $('smart').checked = s.smart_press;
    $('dryrun').checked = next.dry_run;
    $('autostart').checked = s.autostart;
    savedShortcut = s.shortcut;
    defaultShortcut = s.default_shortcut;
    $('shortcut-default').title = t('shortcut.default.title', s.default_shortcut);
    if (!recording) showSaved();
    renderLimit(next.listening.max_minutes);

    // 行は「名前 ?」と、右に点つきの短い値。詳しい内容は「?」の中に出す。
    $('detection').replaceChildren(...next.detection.map((d) => el('div', { className: 'row' },
      el('span', { className: 'row-label', textContent: d.name }, helpButton(d.name, d.detail)),
      el('span', { className: 'row-value' }, el('span', { className: `badge dot ${d.tone}`, textContent: d.state })))));
    $('winusb').hidden = !next.bulk_unbound;

    // 機能の確認状態は件数だけを 1 行に出し、内訳は「?」の中に出す。
    const verified = next.capabilities.filter((c) => c.tone === 'ok').length;
    setText('capabilities', t('caps.count', verified, next.capabilities.length));
    // 状態ごとにまとめて 1 行ずつ（「確認済み — A / B」）。
    const byState = new Map();
    for (const c of next.capabilities) byState.set(c.state, [...(byState.get(c.state) || []), c.label]);
    setHelp('capabilities-help', [...byState].map(([state, labels]) => `${state}:\n${labels.map((label) => `・${label}`).join('\n')}`).join('\n'));
    renderLog(next.log);
    setText('about', `Skydive + Dot Mic Bridge v${next.version}`);
    $('about').title = t('about.config', s.config_path);

    if (pressSeq !== null && next.press > pressSeq) flash($('hero'));
    pressSeq = next.press;
    fitHome();
  }

  // ホームはスクロールさせない。警告の帯やマイクのカードで入りきらないときは、段階的に詰める:
  // 1 = いちばん下の注記を隠す、2 = 補足の注記も隠す、3 = 行の間隔を詰める（見た目は style.css）。
  function fitHome() {
    const home = $('tab-dashboard');
    home.dataset.fit = '0';
    if (home.hidden) return;
    fitSkydiveRow();
    const main = $('main');
    for (const level of ['1', '2', '3']) {
      if (main.scrollHeight <= main.clientHeight) break;
      home.dataset.fit = level;
    }
  }
  window.addEventListener('resize', fitHome);

  let toastTimer;
  const toast = (text) => {
    flow($('toast'), text);
    $('toast').hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { $('toast').hidden = true; }, 3200);
  };

  const showTab = (name) => {
    for (const button of document.querySelectorAll('[data-tab]')) {
      const on = button.dataset.tab === name;
      if (on) button.setAttribute('aria-current', 'page');
      else button.removeAttribute('aria-current');
      $(`tab-${button.dataset.tab}`).hidden = !on;
    }
    if (recording && name !== 'settings') stopRecording();
    // 「完了」のボタンが見えなくなるので、案内の位置の調整も終える。
    if (overlayAdjust && name !== 'settings') send('adjust_overlay', { enabled: false });
    // タブを替えたら先頭から見せる（ログだけは最新の行まで送る）。
    hideHelp();
    fitHome();
    $('main').scrollTop = 0;
    if (name === 'diagnostics') $('log').scrollTop = $('log').scrollHeight;
  };
  for (const button of document.querySelectorAll('[data-tab]')) button.onclick = () => showTab(button.dataset.tab);

  // トグルは Rust の状態が届くまで元の表示に戻し、二重反転を避ける。
  const toggle = (id, handler) => {
    $(id).onchange = () => {
      const wanted = $(id).checked;
      $(id).checked = !wanted;
      handler(wanted);
    };
  };
  toggle('control', (enabled) => send('set_receiver_button_control', { enabled }));
  toggle('smart', (enabled) => send('set_smart_single_press', { enabled }));
  toggle('dryrun', (enabled) => send('set_dry_run', { enabled }));
  toggle('autostart', (enabled) => send('set_autostart', { enabled }));

  $('hero-resume').onclick = () => send('set_receiver_button_control', { enabled: true });
  $('hero-shortcut').onclick = () => { showTab('settings'); $('recorder').focus(); };
  $('hero-dismiss').onclick = () => send('dismiss_guard_warning');
  $('guard-dismiss').onclick = () => send('dismiss_guard_warning');

  // --- 聞き取りの自動停止: ふだんは macOS 風のプルダウン 1 つ -----------------------
  // 「時間を指定…」を選んだときだけ、同じ場所を [分入力] 分後 [保存] [キャンセル] に差し替える。
  const LIMIT_PRESETS = [5, 10, 30];
  const limitOption = (value, text) => el('option', { value, textContent: text });
  function renderLimit(max) {
    lastMax = max;
    const select = $('limit-select');
    const key = `${max === null ? 'off' : max}:${limitOpen}:${lang}`;
    if (select.dataset.key !== key) {
      select.dataset.key = key;
      const minutes = [...LIMIT_PRESETS];
      if (max !== null && !minutes.includes(max)) {
        minutes.push(max);
        minutes.sort((a, b) => a - b);
      }
      const options = minutes.map((n) => limitOption(String(n), t('limit.option', n)));
      options.push(limitOption('off', t('limit.off')), limitOption('custom', t('limit.custom')));
      select.replaceChildren(...options);
    }
    select.value = limitOpen ? 'custom' : (max === null ? 'off' : String(max));
    $('limit-preset').hidden = limitOpen;
    $('limit-custom').hidden = !limitOpen;
  }
  const openLimit = () => {
    limitOpen = true;
    const input = $('minutes');
    input.value = lastMax === null ? '' : String(lastMax);
    renderLimit(lastMax);
    input.focus();
    input.select();
  };
  const closeLimit = () => {
    limitOpen = false;
    renderLimit(lastMax);
  };
  $('limit-select').onchange = () => {
    const value = $('limit-select').value;
    if (value === 'custom') { openLimit(); return; }
    closeLimit();
    send('set_max_listening_minutes', { minutes: value === 'off' ? null : Number(value) });
  };
  $('limit-cancel').onclick = () => closeLimit();
  $('limit-form').onsubmit = (event) => {
    event.preventDefault();
    if (!limitOpen) return;
    const minutes = Number($('minutes').value);
    if (!Number.isInteger(minutes) || minutes < 1 || minutes > 1440) return toast(t('limit.invalid'));
    send('set_max_listening_minutes', { minutes });
    closeLimit();
  };
  $('recorder').onclick = () => { if (!recording) startRecording('recorder'); };
  $('recorder').onblur = () => { if (recording === 'recorder') stopRecording(); };
  $('selector-order').onchange = () => saveSelector({ order: $('selector-order').value });
  $('selector-preview').onclick = () => send('preview_selector');
  $('overlay-style').onchange = () => {
    renderOverlayColorRow();
    send('set_overlay_style', { style: $('overlay-style').value });
    showOverlay();
  };
  $('overlay-adjust').onclick = () => send('adjust_overlay', { enabled: !overlayAdjust });
  $('overlay-reset-place').onclick = () => send('reset_overlay_place');
  for (const [side, id] of Object.entries(overlayColors)) {
    // change は色を決めたときに 1 回だけ届く（選んでいる途中の input では保存しない）。
    $(id).onchange = () => {
      if (!/^#[0-9a-f]{6}$/i.test($(id).value)) return;
      send('set_overlay_color', { side, color: $(id).value });
      showOverlay();
    };
  }
  $('overlay-reset-colors').onclick = () => {
    send('reset_overlay_colors');
    showOverlay();
  };
  $('dots-submit').onchange = () => saveSelector({ dots_submit_key: $('dots-submit').value });
  $('selector-target').onchange = () => {
    saveSelector({ target: $('selector-target').value });
    renderSelectorSettings(selectorSettings);
  };
  $('language').onchange = () => send('set_language', { language: $('language').value });
  // 数値の欄: 範囲の外や整数でない値は保存せず、元の値に戻す。scale は画面の単位 1 あたりの保存値。
  const saveNumeric = (id, field, scale = 1) => {
    const input = $(id);
    input.onchange = () => {
      const value = Math.round(input.valueAsNumber * scale);
      if (!input.validity.valid || !Number.isFinite(value) || (scale === 1 && !Number.isInteger(input.valueAsNumber))) {
        input.value = selectorSettings[field] / scale;
        return;
      }
      saveSelector({ [field]: value });
    };
  };
  saveNumeric('selector-beat', 'beat_ms');
  saveNumeric('selector-undo', 'undo_ms', 1000);
  saveNumeric('dots-delay', 'dots_submit_delay_ms');
  saveNumeric('dots-limit', 'dots_max_minutes');
  $('shortcut-default').onclick = () => { stopRecording(); saveShortcut(defaultShortcut); };
  $('shortcut-clear').onclick = () => { stopRecording(); saveShortcut(''); };
  $('stop-task').onclick = () => send('stop_task');
  // Skydive への接続（ボタン操作用ヘルパーの有効化。初回のみ UAC 確認）と切断。
  const enableHelper = () => {
    send('enable_skydive_helper');
    toast(t('helper.toast.enable'));
  };
  $('hero-enable-helper').onclick = enableHelper;
  $('enable-helper').onclick = enableHelper;
  $('disable-helper').onclick = () => {
    send('disable_skydive_helper');
    toast(t('helper.toast.disable'));
  };
  $('copy-log').onclick = () => send('copy_log');
  $('export').onclick = () => {
    send('export_diagnostics');
    toast(t('log.export.toast'));
  };
  $('exit').onclick = () => send('exit');

  applyLanguage(lang);
  window.smb = { update, toast, showTab, overlayAdjusting };
  send('ready');
})();
