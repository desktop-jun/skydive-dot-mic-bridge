'use strict';
// Exercise the embedded page offline with a mock IPC channel. This test never
// launches Skydive, opens a receiver or changes the host's display language.
const { execFileSync } = require('node:child_process');
const { existsSync, readFileSync, mkdtempSync, rmSync, writeFileSync } = require('node:fs');
const { join } = require('node:path');
const { tmpdir } = require('node:os');
const { pathToFileURL } = require('node:url');
const { strict: assert } = require('node:assert');

function checkPage() {
  const english = document.documentElement.lang === 'en';
  const get = (id) => document.getElementById(id);
  const check = (value, message) => {
    if (!value) throw new Error(message);
  };
  const text = (ja, en) => english ? en : ja;
  const connect = text('Skydive に接続…', 'Connect to Skydive…');
  const authorize = text('許可を始める…', 'Begin authorization…');
  const model = {
    version: 'test',
    status: { key: 'inactive', headline: 'Skydive', next_press: connect, attention: 'allow_skydive_control' },
    rx: { text: text('受信機 接続中', 'Receiver connected'), tone: 'ok' },
    settings: { shortcut: 'Ctrl+Shift+Space', default_shortcut: 'Ctrl+Shift+Space', config_path: 'test' },
    skydive: { key: 'not_running', tone: 'muted', text: text('画面に出ていません', 'Not visible') },
    skydive_helper: { status: 'disconnected' },
    skydive_permission_required: true,
    listening: { max_minutes: null, remaining_s: null },
    consent: { can_begin: true },
    tx: [], log: [], capabilities: [], detection: [], press: 0,
  };
  window.smb.update(model);
  check(get('hero-enable-helper').textContent === connect, 'connect label');
  get('hero-enable-helper').click();
  model.status.attention = 'grant_consent';
  model.skydive_helper.status = 'connected';
  window.smb.update(model);
  check(get('hero-begin').textContent === authorize, 'permission label');
  get('hero-begin').click();
  check(window.calls.join(',') === 'ready,enable_skydive_helper,begin_press_to_consent', 'commands');
  for (const tab of ['dashboard', 'settings', 'diagnostics']) {
    window.smb.showTab(tab);
    const node = get('tab-' + tab);
    check(node.offsetWidth > 0, tab + ' not visible');
    check(get('main').scrollWidth <= get('main').clientWidth + 1, tab + ' too wide');
    check(!node.innerText.includes('undefined'), tab + ' missing strings');
    if (english) check(!/[ぁ-ヿ一-龥]/.test(node.innerText), tab + ' contains Japanese text');
  }
  if (english) {
    for (const node of document.querySelectorAll('[aria-label],[title],[data-help]')) {
      const label = [node.ariaLabel, node.title, node.dataset.help].join(' ');
      check(!/[ぁ-ヿ一-龥]/.test(label), 'untranslated tooltip or label ' + node.id);
    }
  }
  const name = 'マイク 1 <b> {0} $&';
  model.tx = [{ slot: 1, name, connected: true, can_rename: true, badge: { text: 'TX1', tone: 'ok' } }];
  window.smb.update(model);
  check(document.querySelector('.tx-name').textContent === name, 'user text changed');
  check(!document.querySelector('.tx-name b'), 'user label interpreted as markup');
}

const browser = process.env.CHROME_PATH || [
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  '/usr/bin/google-chrome', '/usr/bin/chromium',
].find(existsSync);
assert(browser, 'Set CHROME_PATH to a Chromium browser');
const asset = (name) => readFileSync(join(__dirname, '..', 'assets', name), 'utf8');
const dir = mkdtempSync(join(tmpdir(), 'smb-ui-'));
try {
  for (const lang of ['ja', 'en']) {
    const html = asset('index.html')
      .replace('lang="ja"', 'lang="' + lang + '"')
      .replace('/*__STYLE__*/', () => asset('style.css'))
      .replace('/*__I18N__*/', () => asset('i18n.js'))
      .replace('/*__SCRIPT__*/', () => [
        'window.calls = []; window.ipc = {postMessage(s){ window.calls.push(JSON.parse(s).type); }};',
        asset('app.js'),
        'try { (' + checkPage.toString() + ')(); document.body.dataset.test = "pass"; }',
        'catch (e) { document.body.dataset.test = e.message; }',
      ].join('\n'));
    const filename = join(dir, lang + '.html');
    writeFileSync(filename, html);
    const result = execFileSync(browser, [
      '--headless', '--disable-gpu', '--no-first-run', '--disable-background-networking',
      '--user-data-dir=' + join(dir, lang), '--window-size=520,520', '--dump-dom', pathToFileURL(filename).href,
    ], { timeout: 30000, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
    assert.equal(result.match(/<body[^>]+data-test="([^"]*)"/)?.[1], 'pass', lang + ' dashboard');
    console.log(lang + ' dashboard passed');
  }
} finally {
  rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
}
