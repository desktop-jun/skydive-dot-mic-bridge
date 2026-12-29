'use strict';
// Rust sets the document language before the WebView starts. Only translate
// marked elements in the original markup, never device, log or user data.
const t = (() => {
  const lang = document.documentElement.lang;
  const column = { ja: 0, en: 1, 'zh-Hans': 2, 'zh-Hant': 3 }[lang] ?? 1;

  // Static labels: Japanese is in index.html. Columns: English, simplified Chinese, traditional Chinese.
  if (column !== 0) {
    const labels = {
      navigation: ["Navigation", "页面导航", "頁面導覽"],
      home: ["Home", "主页", "首頁"],
      settings: ["Settings", "设置", "設定"],
      diagnostics: ["Diagnostics", "诊断", "診斷"],
      dismiss: ["Dismiss", "知道了", "知道了"],
      loading: ["Loading…", "正在加载…", "載入中…"],
      statusHelp: ["About this status", "当前状态说明", "目前狀態說明"],
      connect: ["Connect to Skydive…", "连接到 Skydive…", "連線至 Skydive…"],
      authorize: ["Begin authorization…", "开始授权…", "開始授權…"],
      setShortcut: ["Set shortcut…", "设置快捷键…", "設定快速鍵…"],
      lastPress: ["Last press", "上次按键", "上次按鍵"],
      connection: ["Connection", "连接", "連線"],
      connectionHelp: ["About the Skydive connection", "Skydive 连接说明", "Skydive 連線說明"],
      disconnect: ["Disconnect", "断开连接", "中斷連線"],
      status: ["Status", "状态", "狀態"],
      skydiveStatusHelp: ["About Skydive status", "Skydive 状态说明", "Skydive 狀態說明"],
      stop: ["Stop", "停止", "停止"],
      micUsage: ["Mic usage", "麦克风使用情况", "麥克風使用狀態"],
      micUsageHelp: ["About mic usage", "麦克风使用情况说明", "麥克風使用狀態說明"],
      micUsageTip: [
        "Shows whether Skydive is using the mic. The app reads this from Windows audio sessions without changing your audio settings.",
        "显示 Skydive 当前是否在使用麦克风。应用只读取 Windows 音频会话信息，不会更改音频设置。",
        "顯示 Skydive 目前是否正在使用麥克風。應用程式只會讀取 Windows 音訊工作階段資訊，不會變更音訊設定。",
      ],
      lowerButton: ["Lower mic button", "麦克风下方按钮", "麥克風下方按鈕"],
      control: ["Control Skydive with the lower button", "用下方按钮控制 Skydive", "用下方按鈕控制 Skydive"],
      controlHelp: ["About lower button controls", "下方按钮控制说明", "下方按鈕控制說明"],
      controlTip: [
        "When on, press the lower button once to start or stop listening in Skydive.\nWhen off, the button has no effect on Skydive. You can use the mic normally either way.",
        "开启后，按一次麦克风下方按钮即可让 Skydive 开始或停止聆听。\n关闭后，该按钮不会控制 Skydive。无论是否开启，麦克风都能正常使用。",
        "開啟後，按一下麥克風下方按鈕即可讓 Skydive 開始或停止聆聽。\n關閉後，該按鈕不會控制 Skydive。無論是否開啟，麥克風都能正常使用。",
      ],
      permission: ["Button access", "按钮授权", "按鈕授權"],
      permissionHelp: ["About button access", "按钮授权说明", "按鈕授權說明"],
      permissionTip: [
        "Press the lower button once to authorize all mics on this receiver. This first press does not control Skydive.\nIf you revoke access, you’ll need to authorize the button again to use it.",
        "首次使用时，按一次下方按钮即可为同一接收器上的所有麦克风授权。这一次不会控制 Skydive。\n撤销授权后，需重新授权才能用下方按钮控制 Skydive。",
        "初次使用時，按一下下方按鈕即可為同一接收器上的所有麥克風授權。這一次不會控制 Skydive。\n撤銷授權後，需重新授權才能用下方按鈕控制 Skydive。",
      ],
      pending: ["Not authorized", "未授权", "未授權"],
      pressOnce: ["Press the lower button once", "请按一次下方按钮", "請按一下下方按鈕"],
      seconds: ["sec", "秒", "秒"],
      cancel: ["Cancel", "取消", "取消"],
      allowed: ["Authorized", "已授权", "已授權"],
      revokeAccess: ["Revoke access", "撤销授权", "撤銷授權"],
      shortcut: ["Launch shortcut", "启动快捷键", "啟動快速鍵"],
      shortcutHelp: ["About the launch shortcut", "启动快捷键说明", "啟動快速鍵說明"],
      shortcutTip: [
        "The lower button sends this shortcut when Skydive isn’t on screen. Click the box and press the keys together to record a new shortcut.\nClear it (×) to send no keys.",
        "当屏幕上未显示 Skydive 时，下方按钮会发送此快捷键。点击输入框并同时按下所需的按键，即可录入快捷键。\n清除（×）后不发送按键。",
        "當畫面上未顯示 Skydive 時，下方按鈕會送出此快速鍵。按一下輸入框並同時按下所需的按鍵，即可記錄快速鍵。\n清除（×）後不送出按鍵。",
      ],
      defaultKey: ["Default", "默认", "預設"],
      clear: ["Clear", "清除", "清除"],
      clearTitle: ["Clear shortcut", "清除快捷键", "清除快速鍵"],
      stopOnPress: ["Stop a task with one press", "按一次停止当前任务", "按一下停止目前的工作"],
      stopHelp: ["About stopping a task with one press", "单按停止任务说明", "按一下停止工作的說明"],
      stopTip: [
        "When on, press the lower button once while Skydive is working to stop the task.",
        "开启后，Skydive 执行任务时按一次下方按钮即可停止任务。",
        "開啟後，Skydive 執行工作時按一下下方按鈕即可停止工作。",
      ],
      safety: ["Safety", "安全", "安全"],
      autoStop: ["Stop listening after", "自动停止聆听", "自動停止聆聽"],
      autoStopHelp: ["About the listening timer", "自动停止聆听说明", "自動停止聆聽說明"],
      timer: ["Time before listening stops", "自动停止聆听时间", "自動停止聆聽時間"],
      limit: ["Time limit in minutes", "时限（分钟）", "時限（分鐘）"],
      minutes: ["min", "分钟后", "分鐘後"],
      save: ["Save", "保存", "儲存"],
      app: ["App", "应用", "應用程式"],
      autoStart: ["Start at sign-in", "登录时自动启动", "登入時自動啟動"],
      autoStartHelp: ["About starting at sign-in", "登录时自动启动说明", "登入時自動啟動說明"],
      autoStartTip: [
        "Start the app when you sign in to Windows. This is off by default.\nOnly the HKCU\\…\\Run registry entry is used.",
        "开启后，登录 Windows 时会自动启动此应用。默认关闭。\n只在注册表的 HKCU\\…\\Run 下添加启动项。",
        "開啟後，登入 Windows 時會自動啟動此應用程式。預設為關閉。\n只在登錄的 HKCU\\…\\Run 下新增啟動項目。",
      ],
      settingsNote: [
        "This app leaves Windows drivers, DJI device settings and Windows audio settings unchanged.",
        "此应用不会更改 Windows 驱动程序、DJI 设备设置或 Windows 音频设置。",
        "此應用程式不會變更 Windows 驅動程式、DJI 裝置設定或 Windows 音訊設定。",
      ],
      volumeNote: [
        "While the lower button can control Skydive, the app prevents it from raising the volume. Your keyboard volume keys still work.",
        "下方按钮可控制 Skydive 时，应用会自动阻止该按钮调高音量。键盘上的音量键仍可正常使用。",
        "下方按鈕可控制 Skydive 時，應用程式會自動防止該按鈕調高音量。鍵盤上的音量鍵仍可正常使用。",
      ],
      dryRun: ["Dry run (test mode)", "试运行（测试模式）", "試執行（測試模式）"],
      dryRunHelp: ["About dry run", "试运行说明", "試執行說明"],
      dryRunTip: [
        "Test how the app responds. It reads and logs status without controlling Skydive.",
        "开启后，只读取并记录状态，不会控制 Skydive。可用于测试应用的响应。",
        "開啟後，只讀取並記錄狀態，不會控制 Skydive。可用來測試應用程式的反應。",
      ],
      detection: ["Detection", "检测", "偵測"],
      audioHelp: ["About audio routing", "音频路由说明", "音訊路由說明"],
      features: ["Feature checks", "功能验证", "功能驗證"],
      featuresHelp: ["Feature check details", "功能验证详情", "功能驗證詳細資料"],
      winUsb: ["Optional WinUSB setup", "可选：WinUSB 设置", "選用：WinUSB 設定"],
      winUsbIntro: [
        "WinUSB lets the app read serial numbers and battery data. The app does not change drivers. If you bind WinUSB, use only the child interface",
        "WinUSB 用于读取序列号和电池信息。此应用不会更改驱动程序。如需绑定 WinUSB，请仅绑定子接口",
        "WinUSB 用於讀取序號和電池資訊。此應用程式不會變更驅動程式。如需繫結 WinUSB，請僅繫結子介面",
      ],
      winUsbWarning: [
        " (MI_06 for the mobile receiver). Never change the audio interface MI_01 or the entire composite device. Operation after binding has not been tested on hardware.",
        "（移动版接收器为 MI_06）。请勿更改音频接口 MI_01 或整个复合设备。绑定后的运行情况尚未经过实机验证。",
        "（行動版接收器為 MI_06）。請勿變更音訊介面 MI_01 或整個複合裝置。繫結後的運作情況尚未經過實機驗證。",
      ],
      restore: ["To undo the change", "还原步骤", "還原步驟"],
      exitFirst: [
        "Use “Safe exit” to close the app and make sure “Start at sign-in” is off.",
        "选择“安全退出”关闭应用，并确认已关闭“登录时自动启动”。",
        "選擇「安全結束」關閉應用程式，並確認已關閉「登入時自動啟動」。",
      ],
      deviceManager: ["Open Device Manager (Win + X).", "打开设备管理器（Win + X）。", "開啟裝置管理員（Win + X）。"],
      uninstall: [
        "Right-click MI_04 or MI_06 with VID_2CA3 in its hardware ID and select “Uninstall device”.",
        "右键点击硬件 ID 含 VID_2CA3 的 MI_04 或 MI_06，并选择“卸载设备”。",
        "以滑鼠右鍵按一下硬體識別碼含 VID_2CA3 的 MI_04 或 MI_06，選擇「解除安裝裝置」。",
      ],
      removeDriver: [
        "Select the option to remove the driver for this device and confirm.",
        "勾选删除此设备的驱动程序的选项，然后确认。",
        "勾選移除此裝置驅動程式的選項，然後確認。",
      ],
      scan: [
        "Select “Scan for hardware changes” or unplug and reconnect the USB receiver.",
        "选择“扫描检测硬件改动”，或拔下并重新插入 USB 接收器。",
        "選擇「掃描硬體變更」，或拔下並重新插入 USB 接收器。",
      ],
      checkAudio: [
        "Confirm that MI_04 or MI_06 is back to its original state and the DJI audio input is listed.",
        "确认 MI_04 或 MI_06 已恢复原状，并且 DJI 音频输入已显示。",
        "確認 MI_04 或 MI_06 已恢復原狀，且已顯示 DJI 音訊輸入。",
      ],
      log: ["Log", "日志", "記錄"],
      copyLog: ["Copy anonymized log", "复制匿名日志", "複製匿名記錄"],
      export: ["Save diagnostic JSON", "保存诊断 JSON", "儲存診斷 JSON"],
      exit: ["Safe exit", "安全退出", "安全結束"],
    };
    for (const [marker, attribute] of [
      ['data-i18n', null],
      ['data-i18n-aria', 'aria-label'],
      ['data-i18n-help', 'data-help'],
      ['data-i18n-title', 'title'],
    ]) {
      for (const node of document.querySelectorAll('[' + marker + ']')) {
        const value = labels[node.getAttribute(marker)][column - 1];
        // A row can contain a help button after the label. Keep that element intact.
        if (attribute) node.setAttribute(attribute, value);
        else node.firstChild.nodeValue = value;
      }
    }
  }

  // Dynamic messages: Japanese, English, simplified Chinese, traditional Chinese.
  const messages = {
    namePlaceholder: ["名前（空欄で既定名）", "Blank for default name", "留空使用默认名称", "留空使用預設名稱"],
    micName: ["マイクの名前", "Microphone name", "麦克风名称", "麥克風名稱"],
    help: ["{0} の説明", "About {0}", "{0}说明", "{0}說明"],
    rename: ["名前を変更", "Rename", "重命名", "重新命名"],
    renameMic: ["{0} の名前を変更", "Rename {0}", "重命名 {0}", "重新命名 {0}"],
    register: ["登録…", "Register…", "注册…", "註冊…"],
    registerMic: ["このマイクを登録（{0}）", "Register {0}", "注册麦克风（{0}）", "註冊麥克風（{0}）"],
    unknownMic: ["マイクを特定できていません", "Mic identity unknown", "无法识别麦克风", "無法識別麥克風"],
    registerWarning: [
      "このマイクの固有番号は確認できていません。いま接続している1台として登録しますか？\n\n・マイクが2台つながっていると、別のマイクの操作も同じ扱いになります。\n・受信機の再接続・2台目の接続・スリープ復帰で自動的に解除されます。",
      "The mic’s serial number is unavailable. Register it as the only mic on this receiver?\n\n• If two mics are connected, their button presses will be treated alike.\n• Registration ends if you reconnect the receiver, connect another mic or wake the PC from sleep.",
      "无法确认麦克风的序列号。要将它注册为此接收器上唯一的麦克风吗？\n\n• 同时连接两支麦克风时，两者的按键操作会被视为来自同一支麦克风。\n• 重新连接接收器、连接第二支麦克风或电脑从睡眠中唤醒时，注册会自动解除。",
      "無法確認麥克風的序號。要將它註冊為此接收器上唯一的麥克風嗎？\n\n• 同時連接兩支麥克風時，兩者的按鍵操作會被視為來自同一支麥克風。\n• 重新連接接收器、連接第二支麥克風或電腦從睡眠中喚醒時，會自動取消註冊。",
    ],
    registerConfirm: ["登録する", "Register", "注册", "註冊"],
    unregister: ["解除", "Unregister", "取消注册", "取消註冊"],
    unregisterMic: ["登録を解除（{0}）", "Unregister {0}", "取消注册麦克风（{0}）", "取消註冊麥克風（{0}）"],
    registration: ["登録", "Registration", "注册", "註冊"],
    battery: ["電池", "Battery", "电池", "電池"],
    controlMic: [
      "下ボタンで Skydive を操作（{0}）",
      "Control Skydive with the lower button on {0}",
      "用 {0} 的下方按钮控制 Skydive",
      "用 {0} 的下方按鈕控制 Skydive",
    ],
    pressKeys: [
      "キーを同時に押してください（Esc でキャンセル）",
      "Press the keys together (Esc to cancel).",
      "请同时按下所需按键（按 Esc 取消）。",
      "請同時按下所需按鍵（按 Esc 取消）。",
    ],
    unset: ["未設定", "Not set", "未设置", "未設定"],
    recordShortcut: [
      "起動ショートカット: {0}。押すとキーの記録を始めます",
      "Launch shortcut: {0}. Press to record a new shortcut.",
      "启动快捷键：{0}。按下即可录入新快捷键。",
      "啟動快速鍵：{0}。按下即可記錄新的快速鍵。",
    ],
    enterKeys: ["キーを入力…", "Press keys…", "按下按键…", "按下按鍵…"],
    newShortcut: ["起動ショートカットを {0} にします", "Setting the launch shortcut to {0}.", "将启动快捷键设为 {0}。", "將啟動快速鍵設為 {0}。"],
    clearShortcut: ["起動ショートカットを解除します", "Clearing the launch shortcut.", "正在清除启动快捷键。", "正在清除啟動快速鍵。"],
    invalidKey: [
      "このキーは使えません。英数字・F1〜F24・Space・矢印キーなどと組み合わせてください",
      "Unsupported key. Try a letter, number, F1–F24, Space or an arrow key.",
      "不支持此键。请尝试字母、数字、F1–F24、空格键或方向键。",
      "不支援此鍵。請嘗試字母、數字、F1–F24、空白鍵或方向鍵。",
    ],
    needModifier: [
      "Ctrl / Alt / Shift / Win のいずれかと組み合わせて押してください",
      "Hold Ctrl, Alt, Shift or Win while pressing another key.",
      "请同时按住 Ctrl、Alt、Shift 或 Win 中的至少一个键。",
      "請同時按住 Ctrl、Alt、Shift 或 Win 中的至少一個鍵。",
    ],
    interrupted: [
      "記録を中止しました。ほかのアプリが使っているキーは記録できないことがあります。Skydive の標準キーは「既定」ボタンで設定できます",
      "Shortcut recording stopped. Other apps may intercept some keys. Select “Default” to restore the standard Skydive shortcut.",
      "已停止录入快捷键。其他应用占用的按键可能无法录入。选择“默认”可还原 Skydive 的默认快捷键。",
      "已停止記錄快速鍵。其他應用程式使用的按鍵可能無法記錄。選擇「預設」可還原 Skydive 的預設快速鍵。",
    ],
    remaining: ["自動停止まで {0}", "Stops in {0}", "自动停止倒计时 {0}", "自動停止倒數 {0}"],
    checking: ["確認中…", "Checking…", "正在确认…", "確認中…"],
    connectTip: [
      "Skydive は管理者権限で動いているため、そのままではこのアプリから操作できません。\n「Skydive に接続…」を押すと Windows の管理者確認が出ます。「はい」を選ぶと、ボタンを押す操作だけを行う小さなヘルパーが Skydive につながります。",
      "Skydive is running as administrator. To control it, select “Connect to Skydive…” and approve the Windows prompt.\nA small helper will connect to Skydive solely to press its buttons.",
      "Skydive 正以管理员身份运行。请选择“连接到 Skydive…”，然后在 Windows 管理员确认窗口中选择“是”。\n一个仅用于按下按钮的辅助程序将连接到 Skydive。",
      "Skydive 正以系統管理員身分執行。請選擇「連線至 Skydive…」，然後在 Windows 系統管理員確認視窗中選擇「是」。\n一個僅用於按下按鈕的輔助程式將連線至 Skydive。",
    ],
    connectedTip: [
      "ボタンを押す操作だけを行う小さなヘルパーを通じて、Skydive につながっています。\n「切断」を押すと、下ボタンで Skydive を操作できなくなります。",
      "Connected to Skydive through a helper that only presses buttons.\nDisconnecting will stop the lower button from controlling Skydive.",
      "已通过仅用于按下按钮的辅助程序连接到 Skydive。\n断开连接后，下方按钮将无法控制 Skydive。",
      "已透過僅用於按下按鈕的輔助程式連線至 Skydive。\n中斷連線後，下方按鈕將無法控制 Skydive。",
    ],
    directTip: [
      "このアプリから Skydive をそのまま操作できています。管理者の確認は必要ありません。",
      "The app can control Skydive directly without administrator approval.",
      "应用可以直接控制 Skydive，无需管理员批准。",
      "應用程式可直接控制 Skydive，不需要系統管理員核准。",
    ],
    inUse: ["使用中", "In use", "使用中", "使用中"],
    inUseLabel: ["いま Skydive がマイクを使っています", "Skydive is using the mic.", "Skydive 正在使用麦克风。", "Skydive 正在使用麥克風。"],
    notInUse: ["未使用", "Not in use", "未使用", "未使用"],
    notInUseLabel: ["いま Skydive はマイクを使っていません", "Skydive is not using the mic.", "Skydive 未使用麦克风。", "Skydive 未使用麥克風。"],
    unknown: ["未確認", "Unknown", "未确认", "未確認"],
    unknownLabel: ["マイクの使用状態は未確認です", "Mic usage is unknown.", "无法确认麦克风使用情况。", "無法確認麥克風使用狀態。"],
    connected: ["接続済み", "Connected", "已连接", "已連線"],
    failed: ["接続できませんでした", "Connection failed", "连接失败", "連線失敗"],
    disconnected: ["未接続", "Not connected", "未连接", "未連線"],
    restoreShortcut: ["既定のキー（{0}）に戻す", "Restore the default shortcut ({0})", "还原默认快捷键（{0}）", "還原預設快速鍵（{0}）"],
    timerTip: [
      "このアプリが始めた聞き取りを、決めた時間がたつと自動で止めます。\nオフにすると自動では止めません。",
      "Automatically stop listening after the selected time. Only applies when this app started listening.\nChoose “Off” to disable the timer.",
      "仅当此应用启动聆听时，才会在设定时间后自动停止聆听。\n选择“关闭”可禁用计时器。",
      "僅當此應用程式啟動聆聽時，才會在設定時間後自動停止聆聽。\n選擇「關閉」可停用計時器。",
    ],
    verified: ["{0} / {1} 件を確認済み", "{0} of {1} verified", "已验证 {0} / {1} 项", "已驗證 {0} / {1} 項"],
    configPath: ["設定: {0}", "Settings: {0}", "设置：{0}", "設定：{0}"],
    askRevoke: ["許可を取り消しますか？", "Revoke button access?", "撤销按钮授权？", "撤銷按鈕授權？"],
    revokeWarning: [
      "この受信機の下ボタンでは Skydive を操作できなくなります。もう一度使うには、下ボタンを押して許可し直してください。",
      "The lower button will no longer control Skydive on this receiver. To use it again, repeat authorization and press the lower button.",
      "此接收器上的下方按钮将无法再控制 Skydive。若要重新使用，请再次开始授权并按下下方按钮。",
      "此接收器上的下方按鈕將無法再控制 Skydive。若要重新使用，請再次開始授權並按下下方按鈕。",
    ],
    revoke: ["取り消す", "Revoke", "撤销", "撤銷"],
    afterMinutes: ["{0}分後", "{0} min", "{0} 分钟后", "{0} 分鐘後"],
    off: ["オフ", "Off", "关闭", "關閉"],
    custom: ["時間を指定…", "Custom…", "自定义…", "自訂…"],
    invalidLimit: [
      "上限時間は 1〜1440 の整数（分）で入力してください",
      "Enter a whole number of minutes from 1 to 1440.",
      "请输入 1 至 1440 之间的整数（分钟）。",
      "請輸入 1 至 1440 之間的整數（分鐘）。",
    ],
    connecting: [
      "Windows の管理者確認が出ます。「はい」を選ぶと Skydive に接続します",
      "Select “Yes” in the Windows administrator prompt to connect to Skydive.",
      "请在 Windows 管理员确认窗口中选择“是”以连接到 Skydive。",
      "請在 Windows 系統管理員確認視窗中選擇「是」以連線至 Skydive。",
    ],
    disconnecting: ["Skydive との接続を切ります", "Disconnecting from Skydive…", "正在断开与 Skydive 的连接…", "正在中斷與 Skydive 的連線…"],
    saving: [
      "診断レポートを保存します。保存先はログに表示されます",
      "Saving the diagnostic report. Check the log for its location.",
      "正在保存诊断报告。保存位置会显示在日志中。",
      "正在儲存診斷報告。儲存位置會顯示在記錄中。",
    ],
  };

  // A single substitution pass preserves literal braces and dollar signs in user names.
  return (key, ...values) => messages[key][column].replace(/\{(\d+)\}/g, (_, n) => values[n]);
})();
