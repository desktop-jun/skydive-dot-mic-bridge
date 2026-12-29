//! Read-only inspection of a running Skydive.exe process and its window UI
//! Automation (UIA) tree.
//!
//! Uses Toolhelp32 process enumeration, EnumWindows and UI Automation
//! getters only. No input is sent and no property is written.

use serde::Serialize;
use std::mem::size_of;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const TARGET_EXE: &str = "Skydive.exe";
const MAX_UIA_NODES: usize = 1500;
const MAX_UIA_DEPTH: usize = 24;

#[derive(Debug, Clone, Serialize)]
pub struct SkydiveProcess {
    pub pid: u32,
    pub exe_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiNode {
    pub depth: usize,
    pub control_type: i32,
    pub control_type_name: String,
    pub localized_control_type: Option<String>,
    pub name: Option<String>,
    pub automation_id: Option<String>,
    pub class_name: Option<String>,
    pub framework_id: Option<String>,
    pub is_enabled: Option<bool>,
    pub is_offscreen: Option<bool>,
    pub toggle_state: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkydiveWindow {
    pub hwnd: String,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    pub visible: bool,
    pub uia_available: bool,
    pub uia_error: Option<String>,
    pub uia_truncated: bool,
    pub uia_nodes: Vec<UiNode>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkydiveProbe {
    pub running: bool,
    pub processes: Vec<SkydiveProcess>,
    pub windows: Vec<SkydiveWindow>,
    pub uia_available: bool,
    pub uia_error: Option<String>,
    pub notes: Vec<String>,
}

fn utf16z(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

fn control_type_name(id: i32) -> String {
    match id {
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        50039 => "SemanticZoom",
        50040 => "AppBar",
        other => return format!("ControlType({other})"),
    }
    .to_string()
}

fn toggle_state_name(state: ToggleState) -> String {
    match state.0 {
        0 => "Off".to_string(),
        1 => "On".to_string(),
        2 => "Indeterminate".to_string(),
        other => format!("ToggleState({other})"),
    }
}

unsafe fn list_target_processes() -> Result<Vec<SkydiveProcess>, String> {
    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
        .map_err(|e| format!("CreateToolhelp32Snapshot failed: {e}"))?;
    let mut processes = Vec::new();
    let mut entry: PROCESSENTRY32W = std::mem::zeroed();
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    if Process32FirstW(snapshot, &mut entry).is_ok() {
        loop {
            let name = utf16z(&entry.szExeFile);
            if name.eq_ignore_ascii_case(TARGET_EXE) {
                processes.push(SkydiveProcess {
                    pid: entry.th32ProcessID,
                    exe_name: name,
                });
            }
            if Process32NextW(snapshot, &mut entry).is_err() {
                break;
            }
        }
    }
    let _ = CloseHandle(snapshot);
    Ok(processes)
}

struct WindowInfo {
    hwnd: HWND,
    pid: u32,
    title: String,
    class_name: String,
    visible: bool,
}

struct EnumCtx<'a> {
    pids: &'a [u32],
    windows: Vec<WindowInfo>,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    let mut pid = 0u32;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if ctx.pids.contains(&pid) {
        let mut title_buf = [0u16; 1024];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        let title = utf16z(&title_buf[..title_len.max(0) as usize]);
        let mut class_buf = [0u16; 256];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        let class_name = utf16z(&class_buf[..class_len.max(0) as usize]);
        let visible = IsWindowVisible(hwnd).as_bool();
        ctx.windows.push(WindowInfo {
            hwnd,
            pid,
            title,
            class_name,
            visible,
        });
    }
    BOOL(1)
}

unsafe fn list_target_windows(pids: &[u32]) -> Vec<WindowInfo> {
    let mut ctx = EnumCtx {
        pids,
        windows: Vec::new(),
    };
    let ptr = &mut ctx as *mut EnumCtx as isize;
    let _ = EnumWindows(Some(enum_windows_proc), LPARAM(ptr));
    ctx.windows
}

unsafe fn read_node(element: &IUIAutomationElement, depth: usize) -> UiNode {
    let control_type = element.CurrentControlType().map(|t| t.0).unwrap_or(0);
    let localized_control_type = element
        .CurrentLocalizedControlType()
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty());
    let name = element
        .CurrentName()
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty());
    let automation_id = element
        .CurrentAutomationId()
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty());
    let class_name = element
        .CurrentClassName()
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty());
    let framework_id = element
        .CurrentFrameworkId()
        .ok()
        .map(|b| b.to_string())
        .filter(|s| !s.is_empty());
    let is_enabled = element.CurrentIsEnabled().ok().map(|b| b.as_bool());
    let is_offscreen = element.CurrentIsOffscreen().ok().map(|b| b.as_bool());
    let toggle_state = element
        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        .ok()
        .and_then(|p| p.CurrentToggleState().ok())
        .map(toggle_state_name);

    UiNode {
        depth,
        control_type,
        control_type_name: control_type_name(control_type),
        localized_control_type,
        name,
        automation_id,
        class_name,
        framework_id,
        is_enabled,
        is_offscreen,
        toggle_state,
    }
}

unsafe fn walk_tree(
    walker: &IUIAutomationTreeWalker,
    element: &IUIAutomationElement,
    depth: usize,
    nodes: &mut Vec<UiNode>,
    truncated: &mut bool,
) {
    if nodes.len() >= MAX_UIA_NODES {
        *truncated = true;
        return;
    }
    nodes.push(read_node(element, depth));

    let first_child = match walker.GetFirstChildElement(element) {
        Ok(c) => c,
        Err(_) => return,
    };
    if depth >= MAX_UIA_DEPTH {
        *truncated = true;
        return;
    }
    let mut child = first_child;
    loop {
        walk_tree(walker, &child, depth + 1, nodes, truncated);
        if nodes.len() >= MAX_UIA_NODES {
            *truncated = true;
            return;
        }
        match walker.GetNextSiblingElement(&child) {
            Ok(next) => child = next,
            Err(_) => break,
        }
    }
}

unsafe fn dump_window_uia(
    automation: &IUIAutomation,
    window: &WindowInfo,
) -> (bool, Option<String>, bool, Vec<UiNode>) {
    let root = match automation.ElementFromHandle(window.hwnd) {
        Ok(e) => e,
        Err(e) => {
            return (
                false,
                Some(format!("ElementFromHandle failed: {e}")),
                false,
                Vec::new(),
            )
        }
    };
    let walker = match automation.ControlViewWalker() {
        Ok(w) => w,
        Err(e) => {
            return (
                false,
                Some(format!("ControlViewWalker failed: {e}")),
                false,
                Vec::new(),
            )
        }
    };
    let mut nodes = Vec::new();
    let mut truncated = false;
    walk_tree(&walker, &root, 0, &mut nodes, &mut truncated);
    (true, None, truncated, nodes)
}

/// Make the calling thread Per-Monitor-V2 DPI aware and return what it had
/// before (`None` when nothing was changed).
///
/// A thread that is not per-monitor DPI aware makes UI Automation ask the
/// window manager for a coordinate conversion on every step from a top-level
/// window to its children. On the machine this was measured on, that step
/// then waited about 4 s and slowed the windows of every other process down
/// while it waited. `smb-diag.exe` has no DPI manifest.
unsafe fn enter_per_monitor_dpi() -> Option<DPI_AWARENESS_CONTEXT> {
    let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    (previous.0 != 0).then_some(previous)
}

/// Put back what [`enter_per_monitor_dpi`] returned.
unsafe fn leave_per_monitor_dpi(previous: Option<DPI_AWARENESS_CONTEXT>) {
    if let Some(previous) = previous {
        SetThreadDpiAwarenessContext(previous);
    }
}

/// Probe for Skydive.exe and dump its UIA tree (read-only).
pub fn probe_skydive() -> SkydiveProbe {
    unsafe {
        let dpi = enter_per_monitor_dpi();
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let did_init = init.is_ok();

        let result = (|| -> SkydiveProbe {
            let mut notes = Vec::new();
            let processes = match list_target_processes() {
                Ok(p) => p,
                Err(e) => {
                    return SkydiveProbe {
                        running: false,
                        processes: Vec::new(),
                        windows: Vec::new(),
                        uia_available: false,
                        uia_error: Some(e.clone()),
                        notes: vec![format!("process enumeration failed: {e}")],
                    };
                }
            };

            if processes.is_empty() {
                notes.push(format!(
                    "{TARGET_EXE} is not running (no process with that executable name was found)."
                ));
                return SkydiveProbe {
                    running: false,
                    processes,
                    windows: Vec::new(),
                    uia_available: false,
                    uia_error: None,
                    notes,
                };
            }

            notes.push(format!(
                "{TARGET_EXE} is running ({} process(es)).",
                processes.len()
            ));
            let pids: Vec<u32> = processes.iter().map(|p| p.pid).collect();
            let win_infos = list_target_windows(&pids);
            if win_infos.is_empty() {
                notes.push(format!(
                    "{TARGET_EXE} has no top-level windows visible to this session."
                ));
            }

            let automation_result: Result<IUIAutomation, windows::core::Error> =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER);

            let (automation, uia_available, uia_error) = match automation_result {
                Ok(a) => (Some(a), true, None),
                Err(e) => (
                    None,
                    false,
                    Some(format!("CoCreateInstance(CUIAutomation) failed: {e}")),
                ),
            };

            let mut windows = Vec::new();
            for info in &win_infos {
                let (available, window_error, truncated, nodes) = match &automation {
                    Some(a) => dump_window_uia(a, info),
                    None => (false, uia_error.clone(), false, Vec::new()),
                };
                windows.push(SkydiveWindow {
                    hwnd: format!("0x{:X}", info.hwnd.0 as usize),
                    pid: info.pid,
                    title: info.title.clone(),
                    class_name: info.class_name.clone(),
                    visible: info.visible,
                    uia_available: available,
                    uia_error: window_error,
                    uia_truncated: truncated,
                    uia_nodes: nodes,
                });
            }

            SkydiveProbe {
                running: true,
                processes,
                windows,
                uia_available,
                uia_error,
                notes,
            }
        })();

        if did_init {
            CoUninitialize();
        }
        leave_per_monitor_dpi(dpi);
        result
    }
}

/// Render a human-readable Skydive probe report.
pub fn render_skydive(probe: &SkydiveProbe) -> String {
    let mut out = String::new();
    out.push_str("Skydive.exe probe (read-only)\n");
    for note in &probe.notes {
        out.push_str(&format!("  {note}\n"));
    }
    if !probe.running {
        return out;
    }
    for p in &probe.processes {
        out.push_str(&format!("  process: {} (PID {})\n", p.exe_name, p.pid));
    }
    if let Some(err) = &probe.uia_error {
        out.push_str(&format!("  UIA error: {err}\n"));
    }
    if probe.windows.is_empty() {
        out.push_str("  (no top-level windows found for the Skydive process)\n");
    }
    for w in &probe.windows {
        out.push_str(&format!(
            "\n  window {} pid={} visible={} class=\"{}\" title=\"{}\"\n",
            w.hwnd, w.pid, w.visible, w.class_name, w.title
        ));
        if let Some(err) = &w.uia_error {
            out.push_str(&format!("    UIA unavailable: {err}\n"));
            continue;
        }
        if !w.uia_available {
            out.push_str("    UIA unavailable\n");
            continue;
        }
        out.push_str(&format!(
            "    UIA tree: {} element(s){}\n",
            w.uia_nodes.len(),
            if w.uia_truncated { " (truncated)" } else { "" }
        ));
        for n in &w.uia_nodes {
            let indent = "  ".repeat(n.depth);
            let name = n.name.as_deref().unwrap_or("");
            let aid = n.automation_id.as_deref().unwrap_or("");
            let cls = n.class_name.as_deref().unwrap_or("");
            let enabled = n
                .is_enabled
                .map(|b| b.to_string())
                .unwrap_or_else(|| "?".to_string());
            let offscreen = n
                .is_offscreen
                .map(|b| b.to_string())
                .unwrap_or_else(|| "?".to_string());
            let mut line = format!(
                "    {indent}[{}] Name={:?} AutomationId={:?} IsEnabled={} IsOffscreen={}",
                n.control_type_name, name, aid, enabled, offscreen
            );
            if !cls.is_empty() {
                line.push_str(&format!(" ClassName={cls:?}"));
            }
            if let Some(ct) = &n.localized_control_type {
                line.push_str(&format!(" LocalizedControlType={ct:?}"));
            }
            if let Some(fw) = &n.framework_id {
                line.push_str(&format!(" FrameworkId={fw:?}"));
            }
            if let Some(ts) = &n.toggle_state {
                line.push_str(&format!(" ToggleState={ts}"));
            }
            line.push_str(&format!(
                " ControlType={}({})",
                n.control_type_name, n.control_type
            ));
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_type_and_toggle_names() {
        assert_eq!(control_type_name(50000), "Button");
        assert_eq!(control_type_name(50032), "Window");
        assert_eq!(control_type_name(12345), "ControlType(12345)");
        assert_eq!(toggle_state_name(ToggleState(0)), "Off");
        assert_eq!(toggle_state_name(ToggleState(1)), "On");
        assert_eq!(toggle_state_name(ToggleState(2)), "Indeterminate");
    }

    #[test]
    fn uia_reads_desktop_root_element() {
        // Exercises the real UI Automation COM path without requiring
        // Skydive.exe to be running: read the desktop root element and its
        // first child through the control view walker.
        unsafe {
            // As `probe_skydive` does: without it the step to the first child
            // below can wait for seconds.
            let _dpi = enter_per_monitor_dpi();
            let init = CoInitializeEx(None, COINIT_MULTITHREADED);
            let automation: Result<IUIAutomation, _> =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER);
            let automation = match automation {
                Ok(a) => a,
                Err(_) => {
                    // UIA may be unavailable in a non-interactive session; do
                    // not fail the build in that environment.
                    if init.is_ok() {
                        CoUninitialize();
                    }
                    return;
                }
            };
            let hwnd = GetDesktopWindow();
            let root = automation
                .ElementFromHandle(hwnd)
                .expect("desktop root element");
            let walker = automation.ControlViewWalker().expect("control view walker");
            let root_node = read_node(&root, 0);
            assert_ne!(root_node.control_type, 0);
            if let Ok(child) = walker.GetFirstChildElement(&root) {
                let child_node = read_node(&child, 1);
                assert_ne!(child_node.control_type, 0);
            }
            if init.is_ok() {
                CoUninitialize();
            }
        }
    }
}
