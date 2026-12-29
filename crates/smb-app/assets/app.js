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

  // 文字列は必ず textContent で入れる（機器名・TX 名を HTML として解釈しない）。
  const el = (tag, props = {}, ...children) => {
    const node = document.createElement(tag);
    Object.assign(node, props);
    node.append(...children);
    return node;
  };

  const setBadge = (node, badge, extra = '') => {
    node.className = `badge ${badge.tone} ${extra}`;
    node.textContent = badge.text;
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
    pop.textContent = text;
    pop.hidden = false;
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
    return /[。．.！!？?…]$/.test(trimmed) ? trimmed : `${trimmed}。`;
  };
  const helpText = (text) => String(text || '').replace(/\s+$/, '').split('\n').map(withPeriod).join('\n');
  // 説明の文を入れる。文がなければ「?」ごと隠す。開いている最中なら中身も更新する。
  const setHelp = (id, text) => {
    const button = $(id);
    const help = helpText(text);
    if ((button.dataset.help || '') !== help) button.dataset.help = help;
    button.hidden = !help;
    if (helpOwner === button) {
      if (help) pop.textContent = help;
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
    $('confirm-body').textContent = body;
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
    const input = el('input', { type: 'text', value: tx.user_name, maxLength: 32, placeholder: '名前（空欄で既定名）' });
    input.setAttribute('aria-label', 'マイクの名前');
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
    button.setAttribute('aria-label', `${label} の説明`);
    button.dataset.help = helpText(text);
    return button;
  };

  const txCard = (tx) => {
    const head = el('div', { className: 'row tx-head' });
    const title = el('span', { className: 'row-label' }, el('span', { className: 'led on' }));
    head.append(title);
    if (editing === tx.slot) {
      title.append(nameEditor(tx));
    } else {
      title.append(el('span', { className: 'tx-name', textContent: tx.name }));
      if (tx.can_rename) {
        const edit = el('button', {
          type: 'button', className: 'link', textContent: '名前を変更',
          onclick: () => {
            editing = tx.slot;
            renderCards(lastTx);
            const input = $('cards').querySelector('input[type="text"]');
            input.focus();
            input.select();
          },
        });
        edit.setAttribute('aria-label', `${tx.name} の名前を変更`);
        head.append(el('span', { className: 'row-value' }, edit));
      }
    }

    const badge = el('span');
    setBadge(badge, tx.badge, 'dot');
    const actions = el('span', { className: 'row-value' }, badge);
    if (tx.can_register) {
      actions.append(el('button', {
        type: 'button', className: 'btn', textContent: '登録…', ariaLabel: `このマイクを登録（${tx.name}）`,
        onclick: () => {
          if (!tx.register_needs_confirm) return send('register_tx', { slot: tx.slot, confirmed: true });
          ask('マイクを特定できていません',
            'このマイクの固有番号は確認できていません。いま接続している1台として登録しますか？\n\n・マイクが2台つながっていると、別のマイクの操作も同じ扱いになります。\n・受信機の再接続・2台目の接続・スリープ復帰で自動的に解除されます。',
            '登録する', () => send('register_tx', { slot: tx.slot, confirmed: true }));
        },
      }));
    }
    if (tx.can_clear) {
      actions.append(el('button', { type: 'button', className: 'link', textContent: '解除', ariaLabel: `登録を解除（${tx.name}）`, onclick: () => send('clear_tx', { slot: tx.slot }) }));
    }
    const metaLabel = el('span', { className: 'row-label', textContent: '登録' });
    // ゲージ生値は向きが未確認のため、残量の段階表示にはしない（説明の中に文字で出す）。
    if (tx.battery) metaLabel.append(helpButton('電池', tx.battery.text || tx.battery.label));
    const meta = el('div', { className: 'row' }, metaLabel, actions);

    const input = el('input', { type: 'checkbox', className: 'switch', checked: tx.mode === 'skydive', disabled: !tx.can_mode });
    input.setAttribute('role', 'switch');
    input.setAttribute('aria-label', `下ボタンで Skydive を操作（${tx.name}）`);
    input.onchange = () => {
      const mode = input.checked ? 'skydive' : 'normal';
      input.checked = !input.checked;
      send('set_tx_mode', { slot: tx.slot, mode });
    };
    const controlLabel = el('span', { className: 'row-label', textContent: '下ボタンで Skydive を操作' });
    if (tx.mode_reason) controlLabel.append(helpButton('下ボタンで Skydive を操作', tx.mode_reason));
    const control = el('label', { className: 'row' }, controlLabel, input);
    return el('article', { className: 'group tx' }, head, meta, control);
  };

  function renderCards(list) {
    lastTx = list;
    // 内容が同じなら作り直さない（キーボードのフォーカスを保つ）。
    const key = JSON.stringify([list, editing]);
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
  const PROMPT = 'キーを同時に押してください（Esc でキャンセル）';

  let savedShortcut = '';
  let defaultShortcut = '';
  let recording = false;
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
    $('recorder-hint').textContent = text;
    $('recorder-hint').classList.toggle('problem', problem);
  };
  const showSaved = () => {
    showKeys(savedShortcut ? savedShortcut.split('+') : [], '未設定');
    $('recorder').setAttribute('aria-label', `起動ショートカット: ${savedShortcut || '未設定'}。押すとキーの記録を始めます`);
  };
  const stopRecording = (message = '', problem = false) => {
    recording = false;
    $('recorder').classList.remove('recording');
    showSaved();
    hint(message, problem);
  };
  const startRecording = () => {
    recording = true;
    $('recorder').classList.add('recording');
    $('recorder').focus();
    showKeys([], 'キーを入力…');
    hint(PROMPT);
  };
  const saveShortcut = (shortcut) => {
    send('set_shortcut', { shortcut });
    toast(shortcut ? `起動ショートカットを ${shortcut} にします` : '起動ショートカットを解除します');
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
      showKeys(held, 'キーを入力…');
      return;
    }
    if (event.repeat) return;
    swallow = event.code;
    if (event.code === 'Escape' && held.length === 0) return stopRecording();
    const key = keyName(event.code);
    if (!key) return hint('このキーは使えません。英数字・F1〜F24・Space・矢印キーなどと組み合わせてください', true);
    if (held.length === 0) return hint('Ctrl / Alt / Shift / Win のいずれかと組み合わせて押してください', true);
    const shortcut = [...held, key].join('+');
    savedShortcut = shortcut;
    stopRecording();
    saveShortcut(shortcut);
  };
  window.addEventListener('keydown', onRecorderKey, true);
  window.addEventListener('keyup', onRecorderKey, true);
  const INTERRUPTED = '記録を中止しました。ほかのアプリが使っているキーは記録できないことがあります。Skydive の標準キーは「既定」ボタンで設定できます';
  window.addEventListener('blur', () => { if (recording) stopRecording(INTERRUPTED, true); });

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
  const setText = (id, text) => {
    if ($(id).textContent !== text) $(id).textContent = text;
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
    if (remaining !== null) setText('limit', `自動停止まで ${clock(remaining)}`);
    $('hero-shortcut').hidden = status.attention !== 'configure_shortcut';
    $('hero-dismiss').hidden = !status.can_dismiss;
    $('hero-begin').hidden = !(status.attention === 'grant_consent' && next.consent.can_begin && !next.consent.pending);
    // Skydive が管理者権限で動いていて操作できないときは、接続のボタンを出す
    // （押すと Windows の管理者確認が出て、ボタン操作用の小さなヘルパーにつながる）。
    const helperBusy = next.skydive_helper.status === 'starting';
    const needConnect = status.attention === 'allow_skydive_control';
    const connect = $('hero-enable-helper');
    connect.hidden = !needConnect;
    connect.disabled = helperBusy;
    setText('hero-enable-helper', helperBusy ? '確認中…' : CONNECT);
    setHelp('status-help', needConnect ? CONNECT_HELP : '');
  }

  const CONNECT = 'Skydive に接続…';
  const CONNECT_HELP = 'Skydive は管理者権限で動いているため、そのままではこのアプリから操作できません。\n「Skydive に接続…」を押すと Windows の管理者確認が出ます。「はい」を選ぶと、ボタンを押す操作だけを行う小さなヘルパーが Skydive につながります。';
  const CONNECTED_HELP = 'ボタンを押す操作だけを行う小さなヘルパーを通じて、Skydive につながっています。\n「切断」を押すと、下ボタンで Skydive を操作できなくなります。';
  const DIRECT_HELP ='このアプリから Skydive をそのまま操作できています。管理者の確認は必要ありません。';

  function renderSkydiveHelper(helper) {
    // Windows の音声セッションで確かめたマイクの使用状態。取得できていないときは「未確認」。
    const mic = $('sky-mic');
    const [micClass, micText, micFull] = helper.mic_active === true
      ? ['badge dot accent', '使用中', 'いま Skydive がマイクを使っています']
      : helper.mic_active === false
        ? ['badge', '未使用', 'いま Skydive はマイクを使っていません']
        : ['badge', '未確認', 'マイクの使用状態は未確認です'];
    mic.className = micClass;
    mic.textContent = micText;
    mic.setAttribute('aria-label', micFull);
    // 接続: ヘルパー経由でつながっているか、ヘルパーなしでそのまま操作できているか。
    const busy = helper.status === 'starting';
    const connected = helper.status === 'connected';
    const direct = !busy && !connected && !helper.permission_required && ['idle', 'listening', 'task_running'].includes(helper.skydive);
    const badge = $('sky-helper');
    const [tone, text] = connected || direct
      ? ['ok', '接続済み']
      : busy
        ? ['accent', '確認中…']
        : helper.status === 'error'
          ? ['danger', '接続できませんでした']
          : ['muted', '未接続'];
    badge.className = `badge dot ${tone}`;
    badge.textContent = text;
    // PID や直近の結果などの詳しい内容は「?」の中に出す。
    setHelp('sky-helper-detail', direct ? DIRECT_HELP : [connected ? CONNECTED_HELP : CONNECT_HELP, helper.detail_ja].filter(Boolean).join('\n'));
    // つながっていないときだけ「Skydive に接続…」、ヘルパーで接続中のときだけ「切断」を出す。
    // 上の状態カードに同じボタンが出ているときは、こちらには出さない（同じボタンを 2 つ並べない）。
    // 青いボタンは画面に 1 つまで: 状態カードに青いボタンがあれば、こちらは白にする。
    const enable = $('enable-helper');
    enable.hidden = busy || connected || direct || !$('hero-enable-helper').hidden;
    enable.classList.toggle('primary', helper.permission_required && !heroHasPrimary());
    $('disable-helper').hidden = !connected;
  }

  const heroHasPrimary = () => ['hero-enable-helper', 'hero-begin', 'hero-shortcut'].some((id) => !$(id).hidden);

  function renderConsent(consent, cards) {
    // 個体ごとのカードがあるときは、ON/OFF はカード側で操作する。
    const showSwitch = consent.has_consent && !consent.pending;
    $('consent').hidden = !(consent.pending || consent.can_begin || showSwitch);
    $('consent').classList.toggle('waiting', consent.pending);
    $('consent-begin').hidden = !consent.can_begin || consent.pending;
    $('consent-wait').hidden = !consent.pending;
    $('consent-on').hidden = !showSwitch;
    $('consent-granted').hidden = !showSwitch;
    $('countdown').textContent = consent.remaining_s ?? '';
    $('control').checked = consent.button_control;
    $('control').disabled = cards.length > 0;
    // 上の状態カードに同じボタンが出ているときは、こちらには出さない（値の「未許可」だけ残す）。
    $('begin').hidden = !$('hero-begin').hidden;
  }

  function update(next) {
    if (!next) return;
    setBadge($('rx'), next.rx, 'dot');
    $('audio').hidden = !next.audio;
    if (next.audio) setBadge($('audio'), next.audio);
    setHelp('audio-note', next.audio_note);

    renderHero(next);
    // 赤の状態ではヒーローに同じ内容が出るため、帯は重ねない。
    $('guard').hidden = !next.guard || next.status.can_dismiss;
    $('guard-text').textContent = next.guard || '';

    $('feedback').hidden = !next.feedback;
    if (next.feedback) {
      $('feedback').dataset.kind = next.feedback.kind;
      setText('feedback-text', next.feedback.message);
    }

    renderCards(next.tx);
    renderConsent(next.consent, next.tx);
    $('note').hidden = !next.note;
    $('note').textContent = next.note || '';

    const sky = next.skydive;
    setBadge($('sky-state'), sky, 'dot');
    // 直近の操作や、状態を読めない理由は「?」の中に出す（なければ「?」も出さない）。
    setHelp('sky-last', sky.last || '');
    $('stop-task').hidden = !sky.active;
    renderSkydiveHelper({
      status: next.skydive_helper.status,
      pid: next.skydive_helper.pid,
      detail_ja: next.skydive_helper.detail_ja,
      mic_active: next.skydive_mic_active,
      permission_required: next.skydive_permission_required,
      skydive: sky.key,
    });
    // 青いボタンは画面に 1 つまで: 状態カードにも接続の行にもなければ、許可のボタンを青にする。
    const connectIsPrimary = !$('enable-helper').hidden && $('enable-helper').classList.contains('primary');
    $('begin').classList.toggle('primary', !heroHasPrimary() && !connectIsPrimary);

    const s = next.settings;
    $('smart').checked = s.smart_press;
    $('suppress').checked = s.suppress_volume;
    $('dryrun').checked = next.dry_run;
    $('autostart').checked = s.autostart;
    savedShortcut = s.shortcut;
    defaultShortcut = s.default_shortcut;
    $('shortcut-default').title = `既定のキー（${s.default_shortcut}）に戻す`;
    if (!recording) showSaved();
    renderLimit(next.listening.max_minutes);
    setHelp('limit-text', 'このアプリが始めた聞き取りを、決めた時間がたつと自動で止めます。\nオフにすると自動では止めません。');

    // 行は「名前 ?」と、右に点つきの短い値。詳しい内容は「?」の中に出す。
    $('detection').replaceChildren(...next.detection.map((d) => el('div', { className: 'row' },
      el('span', { className: 'row-label', textContent: d.name }, helpButton(d.name, d.detail)),
      el('span', { className: 'row-value' }, el('span', { className: `badge dot ${d.tone}`, textContent: d.state })))));
    $('winusb').hidden = !next.bulk_unbound;

    // 機能の確認状態は件数だけを 1 行に出し、内訳は「?」の中に出す。
    const verified = next.capabilities.filter((c) => c.tone === 'ok').length;
    setText('capabilities', `${verified} / ${next.capabilities.length} 件を確認済み`);
    setHelp('capabilities-help', next.capabilities.map((c) => `${c.label}: ${c.state}`).join('\n'));
    renderLog(next.log);
    setText('about', `Skydive Mic Bridge v${next.version}`);
    $('about').title = `設定: ${s.config_path}`;

    if (pressSeq !== null && next.press > pressSeq) flash($('hero'));
    pressSeq = next.press;
  }

  let toastTimer;
  const toast = (text) => {
    $('toast').textContent = text;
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
    // タブを替えたら先頭から見せる（ログだけは最新の行まで送る）。
    hideHelp();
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
  toggle('suppress', (enabled) => {
    if (!enabled) return send('set_suppress_volume', { enabled });
    ask('「下ボタンの音量アップを防ぐ」をオンにしますか？',
      '・アプリが稼働中で、下ボタンで Skydive を操作できるときだけ、下ボタンで起きる Windows の音量＋を、押した直後 120ms の間に1回だけ抑えます。\n・操作が OFF のときや、ほかのキーボードの音量＋はそのまま通します（押した直後 120ms に重なった場合のみ抑えられます）。\n・この設定をオフにしたとき、下ボタンの操作をオフにしたとき、アプリを終了したときは自動的に解除します。',
      'オンにする', () => send('set_suppress_volume', { enabled: true, confirmed: true }));
  });

  $('begin').onclick = () => send('begin_press_to_consent');
  $('hero-begin').onclick = () => send('begin_press_to_consent');
  $('cancel').onclick = () => send('cancel_press_to_consent');
  $('revoke').onclick = () => ask('許可を取り消しますか？',
    'この受信機の下ボタンでは Skydive を操作できなくなります。もう一度使うには、下ボタンを押して許可し直してください。',
    '取り消す', () => send('revoke_receiver_consent'));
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
    const key = `${max === null ? 'off' : max}:${limitOpen}`;
    if (select.dataset.key !== key) {
      select.dataset.key = key;
      const minutes = [...LIMIT_PRESETS];
      if (max !== null && !minutes.includes(max)) {
        minutes.push(max);
        minutes.sort((a, b) => a - b);
      }
      const options = minutes.map((n) => limitOption(String(n), `${n}分後`));
      options.push(limitOption('off', 'オフ'), limitOption('custom', '時間を指定…'));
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
    if (!Number.isInteger(minutes) || minutes < 1 || minutes > 1440) return toast('上限時間は 1〜1440 の整数（分）で入力してください');
    send('set_max_listening_minutes', { minutes });
    closeLimit();
  };
  $('recorder').onclick = () => { if (!recording) startRecording(); };
  $('recorder').onblur = () => { if (recording) stopRecording(); };
  $('shortcut-default').onclick = () => { stopRecording(); saveShortcut(defaultShortcut); };
  $('shortcut-clear').onclick = () => { stopRecording(); saveShortcut(''); };
  $('stop-task').onclick = () => send('stop_task');
  // Skydive への接続（ボタン操作用ヘルパーの有効化。初回のみ UAC 確認）と切断。
  const enableHelper = () => {
    send('enable_skydive_helper');
    toast('Windows の管理者確認が出ます。「はい」を選ぶと Skydive に接続します');
  };
  $('hero-enable-helper').onclick = enableHelper;
  $('enable-helper').onclick = enableHelper;
  $('disable-helper').onclick = () => {
    send('disable_skydive_helper');
    toast('Skydive との接続を切ります');
  };
  $('copy-log').onclick = () => send('copy_log');
  $('export').onclick = () => {
    send('export_diagnostics');
    toast('診断レポートを保存します。保存先はログに表示されます');
  };
  $('exit').onclick = () => send('exit');

  window.smb = { update, toast, showTab };
  send('ready');
})();
