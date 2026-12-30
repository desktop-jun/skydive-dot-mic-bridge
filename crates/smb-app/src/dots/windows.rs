use std::mem::size_of;

use windows::core::{Interface, BSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationCondition, IUIAutomationElement, IUIAutomationInvokePattern,
    PropertyConditionFlags, PropertyConditionFlags_IgnoreCase,
    PropertyConditionFlags_MatchSubstring, PropertyConditionFlags_None, TreeScope_Descendants,
    UIA_AriaPropertiesPropertyId, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_ListItemControlTypeId, UIA_NamePropertyId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LWIN, VK_OEM_PERIOD, VK_RMENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, PeekMessageW, SetForegroundWindow,
    ShowWindow, MSG, PM_NOREMOVE, SW_RESTORE, SW_SHOW,
};

use super::{
    aria_current_page, is_dot_entry, Availability, DotRoute, DotsButton, DotsControls,
    DotsDestination, DotsUi, DotsWindow, LANDMARK_FRAGMENTS, LANDMARK_NAMES, STARTING_NAMES,
};
use smb_core::{tr, trf};

/// The runtime calls this backend from its non-UI worker.
pub struct WindowsDotsUi;

fn process_image(process: u32) -> Option<String> {
    // SAFETY: the process handle is opened for image metadata and closed on every path.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut image = vec![0u16; 32_768];
        let mut length = image.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        Some(String::from_utf16_lossy(&image[..length as usize]))
    }
}

fn chatgpt_package(image: &str) -> Option<bool> {
    let (parent, name) = image.rsplit_once(['\\', '/'])?;
    if !name.eq_ignore_ascii_case("ChatGPT.exe") {
        return None;
    }
    Some(parent.split(['\\', '/']).any(|component| {
        let component = component.to_ascii_lowercase();
        ["openai.codex", "openai.chatgpt"].iter().any(|package| {
            component == *package
                || component
                    .strip_prefix(package)
                    .is_some_and(|s| s.starts_with('_'))
        })
    }))
}

struct Candidate {
    target: DotsWindow,
    rank: (bool, bool, i64),
}

fn find_window() -> Result<Option<DotsWindow>, String> {
    unsafe extern "system" fn consider(hwnd: HWND, param: LPARAM) -> BOOL {
        let mut class = [0u16; 64];
        let length = GetClassNameW(hwnd, &mut class);
        if length <= 0
            || String::from_utf16_lossy(&class[..length as usize]) != "Chrome_WidgetWin_1"
        {
            return BOOL(1);
        }
        let mut process = 0;
        if GetWindowThreadProcessId(hwnd, Some(&mut process)) == 0 {
            return BOOL(1);
        }
        let Some(preferred_package) =
            process_image(process).and_then(|image| chatgpt_package(&image))
        else {
            return BOOL(1);
        };
        let mut rect = RECT::default();
        let area = if GetWindowRect(hwnd, &mut rect).is_ok() {
            let width = i64::from(rect.right) - i64::from(rect.left);
            let height = i64::from(rect.bottom) - i64::from(rect.top);
            width.max(0).saturating_mul(height.max(0))
        } else {
            0
        };
        let rank = (
            IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool(),
            preferred_package,
            area,
        );
        let best = &mut *(param.0 as *mut Option<Candidate>);
        if best.as_ref().is_none_or(|best| rank > best.rank) {
            *best = Some(Candidate {
                target: DotsWindow {
                    handle: hwnd.0,
                    process,
                },
                rank,
            });
        }
        BOOL(1)
    }

    let mut best: Option<Candidate> = None;
    // SAFETY: EnumWindows calls consider synchronously while best is in scope.
    unsafe {
        EnumWindows(
            Some(consider),
            LPARAM((&mut best as *mut Option<Candidate>) as isize),
        )
    }
    .map_err(|error| {
        trf!(
            "Dot のウィンドウを検索できません ({error})",
            "Couldn't search for the Dot window ({error})"
        )
    })?;
    Ok(best.map(|candidate| candidate.target))
}

fn window_thread(window: DotsWindow) -> Result<u32, String> {
    let mut process = 0;
    // SAFETY: this only reads the native window's owning thread and process.
    let thread = unsafe { GetWindowThreadProcessId(HWND(window.handle), Some(&mut process)) };
    if thread == 0 || window.process != process {
        return Err(tr!(
            "Dot のウィンドウが閉じたか変わりました",
            "The Dot window was closed or changed"
        )
        .into());
    }
    Ok(thread)
}

struct InputAttachments {
    current: u32,
    threads: Vec<u32>,
}

impl InputAttachments {
    unsafe fn new(foreground: HWND, target_thread: u32) -> Self {
        // This worker may not yet own a message queue.
        let _ = PeekMessageW(&mut MSG::default(), HWND(0), 0, 0, PM_NOREMOVE);
        let foreground_thread = GetWindowThreadProcessId(foreground, None);
        let current = GetCurrentThreadId();
        let mut threads = Vec::new();
        for thread in [foreground_thread, target_thread] {
            if thread != 0
                && thread != current
                && !threads.contains(&thread)
                && AttachThreadInput(current, thread, true).as_bool()
            {
                threads.push(thread);
            }
        }
        Self { current, threads }
    }
}

impl Drop for InputAttachments {
    fn drop(&mut self) {
        for &thread in self.threads.iter().rev() {
            // SAFETY: each stored attachment succeeded on this thread.
            unsafe {
                let _ = AttachThreadInput(self.current, thread, false);
            }
        }
    }
}

fn show_window(window: DotsWindow) -> Result<(), String> {
    let target_thread = window_thread(window)?;
    let hwnd = HWND(window.handle);
    // SAFETY: the handle and PID were verified. Input queues are detached before returning.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let foreground = GetForegroundWindow();
        if foreground != hwnd {
            let _attachments = InputAttachments::new(foreground, target_thread);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
    }
    Ok(())
}

struct ComApartment;

impl ComApartment {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: this is an MTA worker and the guard balances successful calls.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: this guard is dropped on the thread that initialized COM.
        unsafe {
            CoUninitialize();
        }
    }
}

fn in_window<T>(
    window: DotsWindow,
    run: impl FnOnce(&IUIAutomation, &IUIAutomationElement) -> windows::core::Result<T>,
) -> Result<T, String> {
    window_thread(window)?;
    let call = || -> windows::core::Result<T> {
        let _com = ComApartment::new()?;
        // SAFETY: UIA interfaces stay within the worker's active COM apartment.
        unsafe {
            let automation: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            automation.SetConnectionTimeout(350)?;
            automation.SetTransactionTimeout(450)?;
            let automation: IUIAutomation = automation.cast()?;
            let root = automation.ElementFromHandle(HWND(window.handle))?;
            if root.CurrentProcessId()? as u32 != window.process {
                return Err(windows::core::Error::new(
                    windows::Win32::Foundation::E_FAIL,
                    "Dot window changed",
                ));
            }
            run(&automation, &root)
        }
    };
    call().map_err(|error| {
        trf!(
            "Dot の画面を操作できません ({error})",
            "Can't control the Dot window ({error})"
        )
    })
}

#[derive(Default)]
struct Snapshot {
    controls: DotsControls,
    patterns: [Option<IUIAutomationInvokePattern>; DotsButton::ALL.len()],
    /// The button inside the sidebar entry that opens the dot.
    sidebar: Option<IUIAutomationInvokePattern>,
}

unsafe fn of_type(
    automation: &IUIAutomation,
    kind: UIA_CONTROLTYPE_ID,
) -> windows::core::Result<IUIAutomationCondition> {
    automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0))
}

/// The invoke pattern of an element that is enabled and can be invoked.
unsafe fn usable(
    element: &IUIAutomationElement,
) -> windows::core::Result<Option<IUIAutomationInvokePattern>> {
    Ok(if element.CachedIsEnabled()?.as_bool() {
        element
            .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            .ok()
    } else {
        None
    })
}

/// Read one sidebar entry named "dot": whether it is marked as the current
/// page (on the entry or on the button inside it), and that button.
unsafe fn read_dot_entry(
    entry: &IUIAutomationElement,
    buttons: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    snapshot: &mut Snapshot,
) -> windows::core::Result<()> {
    let mut current = aria_current_page(&entry.CachedAriaProperties()?.to_string());
    let mut button = Availability::Missing;
    let mut pattern = None;
    let inside = entry.FindAllBuildCache(TreeScope_Descendants, buttons, cache)?;
    for index in 0..inside.Length()? {
        let element = inside.GetElement(index)?;
        if element.CachedIsOffscreen()?.as_bool() {
            continue;
        }
        current |= aria_current_page(&element.CachedAriaProperties()?.to_string());
        let invoke = usable(&element)?;
        button = match button {
            Availability::Missing if invoke.is_some() => Availability::Ready,
            Availability::Missing => Availability::Unavailable,
            _ => Availability::Ambiguous,
        };
        pattern = invoke;
    }
    let first = snapshot.controls.sidebar() == Availability::Missing && snapshot.sidebar.is_none();
    snapshot.controls.see_dot_entry(current, button);
    snapshot.sidebar = if first && snapshot.controls.sidebar() == Availability::Ready {
        pattern
    } else {
        None
    };
    Ok(())
}

unsafe fn named(
    automation: &IUIAutomation,
    name: &str,
    flags: PropertyConditionFlags,
) -> windows::core::Result<IUIAutomationCondition> {
    automation.CreatePropertyConditionEx(
        UIA_NamePropertyId,
        &VARIANT::from(BSTR::from(name)),
        flags,
    )
}

/// Everything a read looks for, by name: the dictation controls and the
/// "starting" text exactly, the landmarks of the dot's screen and of an
/// ordinary chat by a part of their name, and the sidebar entry "dot".
unsafe fn search(automation: &IUIAutomation) -> windows::core::Result<IUIAutomationCondition> {
    let mut conditions = Vec::new();
    for name in DotsButton::ALL
        .into_iter()
        .flat_map(|button| button.names().iter().copied())
        .chain(STARTING_NAMES)
    {
        conditions.push(Some(named(automation, name, PropertyConditionFlags_None)?));
    }
    let part = PropertyConditionFlags(
        PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
    );
    let parts = LANDMARK_FRAGMENTS
        .iter()
        .map(|name| named(automation, name, part).map(Some))
        .collect::<windows::core::Result<Vec<_>>>();
    match parts {
        Ok(parts) => conditions.extend(parts),
        // Searching for a part of a name needs Windows 10 1809 or later.
        Err(_) => {
            for name in LANDMARK_NAMES {
                conditions.push(Some(named(automation, name, PropertyConditionFlags_None)?));
            }
        }
    }
    conditions.push(Some(automation.CreateAndCondition(
        &of_type(automation, UIA_ListItemControlTypeId)?,
        &named(automation, "dot", PropertyConditionFlags_IgnoreCase)?,
    )?));
    automation.CreateOrConditionFromNativeArray(&conditions)
}

fn read_controls(
    automation: &IUIAutomation,
    root: &IUIAutomationElement,
) -> windows::core::Result<Snapshot> {
    // SAFETY: the search is confined to the verified root's descendants, and
    // it only reads.
    unsafe {
        let cache = automation.CreateCacheRequest()?;
        for property in [
            UIA_NamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_AriaPropertiesPropertyId,
        ] {
            cache.AddProperty(property)?;
        }
        let buttons = of_type(automation, UIA_ButtonControlTypeId)?;
        let elements =
            root.FindAllBuildCache(TreeScope_Descendants, &search(automation)?, &cache)?;
        let mut snapshot = Snapshot::default();
        for index in 0..elements.Length()? {
            let element = elements.GetElement(index)?;
            if element.CachedIsOffscreen()?.as_bool() {
                continue;
            }
            let name = element.CachedName()?.to_string();
            if STARTING_NAMES.contains(&name.as_str()) {
                snapshot.controls.starting = true;
                continue;
            }
            let kind = element.CachedControlType()?;
            if kind == UIA_ListItemControlTypeId {
                if is_dot_entry(&name) {
                    read_dot_entry(&element, &buttons, &cache, &mut snapshot)?;
                }
                continue;
            }
            if kind != UIA_ButtonControlTypeId {
                continue;
            }
            let pattern = if DotsButton::from_name(&name).is_some() {
                usable(&element)?
            } else {
                None
            };
            if let Some(button) = snapshot.controls.see_button(&name, pattern.is_some()) {
                snapshot.patterns[button as usize] = pattern;
            }
        }
        Ok(snapshot)
    }
}

/// The dictation shortcut of an ordinary chat.
const TOGGLE_KEYS: [VIRTUAL_KEY; 3] = [VK_CONTROL, VK_SHIFT, VIRTUAL_KEY(b'D' as u16)];
/// ChatGPT's own "Open your dot" shortcut, as it ships.
const OPEN_DOT_KEYS: [VIRTUAL_KEY; 2] = [VK_CONTROL, VK_OEM_PERIOD];
/// A chord is never sent on top of a key that would change its meaning.
const MODIFIERS: [VIRTUAL_KEY; 6] = [VK_CONTROL, VK_SHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN];

fn key_event(key: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                ..Default::default()
            },
        },
    }
}

/// Press and release `keys` as one chord: down in order, up in reverse.
fn chord_events(keys: &[VIRTUAL_KEY]) -> Vec<INPUT> {
    keys.iter()
        .map(|&key| key_event(key, false))
        .chain(keys.iter().rev().map(|&key| key_event(key, true)))
        .collect()
}

/// Send one chord to `window`, and only when it is verified to be in front
/// and no key of the chord and no modifier is held down.
fn send_chord(window: DotsWindow, keys: &[VIRTUAL_KEY]) -> Result<(), String> {
    let events = chord_events(keys);
    // SAFETY: validates the destination, and injects a single balanced shortcut.
    unsafe {
        if keys
            .iter()
            .chain(&MODIFIERS)
            .any(|key| GetAsyncKeyState(i32::from(key.0)) < 0)
        {
            return Err(tr!(
                "キーが押されているため Dot の操作を中止しました",
                "A key is being held down, so the Dot action was canceled"
            )
            .into());
        }
        window_thread(window)?;
        if GetForegroundWindow() != HWND(window.handle) {
            return Err(tr!(
                "Dot のウィンドウの前面化を確認できません",
                "Couldn't confirm that the Dot window is in front"
            )
            .into());
        }
        let size = size_of::<INPUT>() as i32;
        let sent = SendInput(&events, size) as usize;
        if sent == events.len() {
            return Ok(());
        }
        let count = keys.len();
        let held = sent.min(count).saturating_sub(sent.saturating_sub(count));
        for &key in keys[..held].iter().rev() {
            let _ = SendInput(&[key_event(key, true)], size);
        }
    }
    Err(tr!(
        "Dot のショートカットキーを送れません",
        "Couldn't send the Dot shortcut"
    )
    .into())
}

fn changed(what: &'static str) -> windows::core::Error {
    windows::core::Error::new(windows::Win32::Foundation::E_FAIL, what)
}

impl DotsUi for WindowsDotsUi {
    fn window_present(&self) -> Option<bool> {
        find_window().ok().map(|window| window.is_some())
    }

    fn open(&mut self) -> Result<DotsWindow, String> {
        let window = find_window()?.ok_or(tr!(
            "ChatGPT アプリが見つかりません。ChatGPT を起動してください",
            "Couldn't find the ChatGPT app. Open ChatGPT"
        ))?;
        show_window(window)?;
        // Window activation may be restricted. UIA can still invoke within the verified root.
        let _ = in_window(window, |_, root| unsafe { root.SetFocus() });
        Ok(window)
    }

    fn controls(&mut self, window: DotsWindow) -> Result<DotsControls, String> {
        in_window(window, |automation, root| {
            Ok(read_controls(automation, root)?.controls)
        })
    }

    fn invoke(
        &mut self,
        window: DotsWindow,
        button: DotsButton,
        destination: DotsDestination,
    ) -> Result<(), String> {
        in_window(window, |automation, root| {
            // Judged on a fresh read: the screen may have changed since the
            // caller looked.
            let snapshot = read_controls(automation, root)?;
            if !snapshot.controls.allows(destination, button) {
                return Err(changed("Dot button changed"));
            }
            let pattern = snapshot.patterns[button as usize]
                .as_ref()
                .ok_or_else(|| changed("Dot button changed"))?;
            // SAFETY: the pattern belongs to the unique, enabled button in the verified root.
            unsafe { pattern.Invoke() }
        })
    }

    fn toggle(&mut self, window: DotsWindow) -> Result<(), String> {
        send_chord(window, &TOGGLE_KEYS)
    }

    fn navigate(&mut self, window: DotsWindow, route: DotRoute) -> Result<(), String> {
        match route {
            DotRoute::Sidebar => in_window(window, |automation, root| {
                let snapshot = read_controls(automation, root)?;
                if snapshot.controls.on_dot() {
                    return Ok(());
                }
                let pattern = snapshot
                    .sidebar
                    .as_ref()
                    .ok_or_else(|| changed("dot entry changed"))?;
                // SAFETY: the pattern belongs to the only sidebar entry named
                // "dot" in the verified root.
                unsafe { pattern.Invoke() }
            }),
            DotRoute::Shortcut => send_chord(window, &OPEN_DOT_KEYS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_are_balanced_and_the_dot_is_opened_with_control_period() {
        for keys in [&TOGGLE_KEYS[..], &OPEN_DOT_KEYS[..]] {
            let events = chord_events(keys);
            assert_eq!(events.len(), keys.len() * 2);
            for (index, event) in events.iter().enumerate() {
                // SAFETY: every event was built as a keyboard event.
                let key = unsafe { event.Anonymous.ki };
                let (expected, up) = if index < keys.len() {
                    (keys[index], false)
                } else {
                    (keys[events.len() - 1 - index], true)
                };
                assert_eq!(key.wVk, expected);
                assert_eq!(key.dwFlags == KEYEVENTF_KEYUP, up);
            }
        }
        assert_eq!(OPEN_DOT_KEYS, [VK_CONTROL, VK_OEM_PERIOD]);
        // Shift or Alt on top of it would make it another shortcut.
        for key in [VK_SHIFT, VK_CONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN] {
            assert!(MODIFIERS.contains(&key));
        }
    }

    /// Reads the ChatGPT window that is open on this PC, once, and prints
    /// what was recognised (never a name or any text of the window). Nothing
    /// is brought to the front, focused, invoked or typed.
    /// `cargo test -p smb-app live_read_only -- --ignored --nocapture`
    #[test]
    #[ignore = "reads the ChatGPT window of this PC; run by hand"]
    fn live_read_only_probe() {
        let Some(window) = find_window().unwrap() else {
            println!("no ChatGPT window");
            return;
        };
        // SAFETY: reads the state of the window; changes nothing.
        unsafe {
            let hwnd = HWND(window.handle);
            println!(
                "minimized={} visible={} foreground={}",
                IsIconic(hwnd).as_bool(),
                IsWindowVisible(hwnd).as_bool(),
                GetForegroundWindow() == hwnd
            );
        }
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let read = in_window(window, |automation, root| {
                Ok(read_controls(automation, root)?.controls)
            });
            let took = started.elapsed();
            match read {
                Ok(controls) => println!(
                    "{} ms: {controls:?} on_dot={}",
                    took.as_millis(),
                    controls.on_dot()
                ),
                Err(error) => println!("{} ms: read failed: {error}", took.as_millis()),
            }
        }
    }

    #[test]
    fn identifies_chatgpt_by_executable_and_prefers_openai_packages() {
        assert_eq!(
            chatgpt_package(r"C:\WindowsApps\OpenAI.Codex_26.1218.14179.0\app\ChatGPT.exe"),
            Some(true)
        );
        assert_eq!(
            chatgpt_package(r"C:\WindowsApps\OpenAI.ChatGPT_1.0\chatgpt.EXE"),
            Some(true)
        );
        assert_eq!(chatgpt_package(r"C:\Other\ChatGPT.exe"), Some(false));
        assert_eq!(
            chatgpt_package(r"C:\OpenAI.CodexLookalike\ChatGPT.exe"),
            Some(false)
        );
        assert_eq!(
            chatgpt_package(r"C:\WindowsApps\OpenAI.Codex_1\chrome.exe"),
            None
        );
    }
}
