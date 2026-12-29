//! `smb-diag watch-hid`: read-only monitoring of DJI HID collections plus
//! Windows Raw Input.
//!
//! * Every DJI HID top-level collection is opened with `GENERIC_READ` and
//!   `FILE_SHARE_READ | FILE_SHARE_WRITE`; nothing is written.
//! * A reader thread per opened collection blocks on `ReadFile` and forwards
//!   reports to the main thread through a channel.
//! * The main thread also pumps a hidden window registered for Raw Input with
//!   `RIDEV_INPUTSINK`. Raw input events from non-DJI devices are counted only.

use std::io::Write;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::IO::CancelIoEx;

use crate::hid::{self, HidCollection};
use crate::rawinput::{RawInputCounters, RawInputMonitor, RawInputReport};
use crate::usages;

/// Owned read-only handle. Marked `Send` because the raw handle value is
/// passed to a reader thread; the handle itself is closed on the main thread
/// only after all reader threads have been joined.
struct OpenHandle(HANDLE);
unsafe impl Send for OpenHandle {}

impl Drop for OpenHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

enum ReaderEvent {
    Report { idx: usize, data: Vec<u8> },
    Error { idx: usize, message: String },
}

fn reader_loop(idx: usize, handle: isize, buf_len: usize, tx: Sender<ReaderEvent>) {
    let h = HANDLE(handle);
    loop {
        let mut buf = vec![0u8; buf_len];
        match hid::read_input_report(h, &mut buf) {
            Ok(n) if n > 0 => {
                buf.truncate(n);
                if tx.send(ReaderEvent::Report { idx, data: buf }).is_err() {
                    break;
                }
            }
            Ok(_) => {}
            Err(e) => {
                let _ = tx.send(ReaderEvent::Error { idx, message: e });
                break;
            }
        }
    }
}

fn collection_label(col: &HidCollection) -> String {
    col.info
        .col_label
        .clone()
        .unwrap_or_else(|| hid::col_label_from_usage_page(col.info.usage_page).to_string())
}

fn emit_report<W: Write>(
    out: &mut W,
    start: Instant,
    source: &str,
    col: Option<&HidCollection>,
    fallback_label: &str,
    data: &[u8],
) {
    let elapsed = start.elapsed().as_secs_f64();
    let (label, usage_page, usage, report_id) = match col {
        Some(c) => (
            collection_label(c),
            c.info.usage_page,
            c.info.usage,
            if c.uses_report_ids && !data.is_empty() {
                data[0]
            } else {
                0
            },
        ),
        None => (
            fallback_label.to_string(),
            0u16,
            0u16,
            *data.first().unwrap_or(&0),
        ),
    };

    let hex = data
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    let _ = writeln!(
        out,
        "[+{:06.3}s] [{}] [{} UP=0x{:04X} U=0x{:04X}] ReportID=0x{:02X} Len={} Hex={}",
        elapsed,
        source,
        label,
        usage_page,
        usage,
        report_id,
        data.len(),
        hex
    );
    if let Some(c) = col {
        let decoded = c.decode_report(data);
        if !decoded.is_empty() {
            for (page, usage) in decoded {
                let _ = writeln!(out, "    decoded: {}", usages::format_usage(page, usage));
            }
        } else if !data.is_empty() {
            let _ = writeln!(out, "    decoded: (no button usage set in this report)");
        }
    }
    let _ = out.flush();
}

fn match_collection_index(cols: &[HidCollection], report: &RawInputReport) -> Option<usize> {
    let lower = report.device_path.to_ascii_lowercase();
    if let Some((idx, _)) = cols
        .iter()
        .enumerate()
        .find(|(_, c)| c.info.path.to_ascii_lowercase() == lower)
    {
        return Some(idx);
    }
    if let Some(label) = &report.col_label {
        if let Some((idx, _)) = cols
            .iter()
            .enumerate()
            .find(|(_, c)| collection_label(c).eq_ignore_ascii_case(label))
        {
            return Some(idx);
        }
    }
    None
}

struct CollectionStats {
    label: String,
    opened: bool,
    reports: u64,
    bytes: u64,
    errors: u64,
}

/// Run the watch-hid command for `seconds` seconds. Strictly read-only.
pub fn run_watch(seconds: u64) -> Result<(), String> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let mut cols = hid::enumerate_dji_hid()?;
    let _ = writeln!(
        out,
        "DJI HID collections (VID 0x2CA3): {} found",
        cols.len()
    );

    let mut handles: Vec<Option<OpenHandle>> = Vec::new();
    let mut stats: Vec<CollectionStats> = Vec::new();

    for col in cols.iter_mut() {
        let label = collection_label(col);
        match hid::open_read_only(&col.path_wide) {
            Ok(h) => {
                col.info.open_readonly_ok = true;
                col.info.open_readonly_error = None;
                handles.push(Some(OpenHandle(h)));
                stats.push(CollectionStats {
                    label: label.clone(),
                    opened: true,
                    reports: 0,
                    bytes: 0,
                    errors: 0,
                });
                let _ = writeln!(out, "  [Open] {} read-only: OK ({})", label, col.info.path);
            }
            Err(e) => {
                col.info.open_readonly_ok = false;
                col.info.open_readonly_error = Some(e.clone());
                handles.push(None);
                stats.push(CollectionStats {
                    label: label.clone(),
                    opened: false,
                    reports: 0,
                    bytes: 0,
                    errors: 0,
                });
                let _ = writeln!(
                    out,
                    "  [Open] {} read-only: FAILED error=0x{} ({})",
                    label, e, col.info.path
                );
            }
        }
        let _ = writeln!(
            out,
            "         usage page=0x{:04X} usage=0x{:04X} input_report_len={} output_report_len={}",
            col.info.usage_page,
            col.info.usage,
            col.info.input_report_len,
            col.info.output_report_len
        );
    }
    let _ = out.flush();

    if cols.is_empty() {
        let _ = writeln!(
            out,
            "No DJI HID collections were found; nothing to monitor."
        );
        let _ = out.flush();
        return Ok(());
    }

    let monitor = RawInputMonitor::new()?;
    let _ = writeln!(out, "Raw Input (RIDEV_INPUTSINK) registrations:");
    for reg in monitor.registrations() {
        let _ = writeln!(
            out,
            "  [RawInput] page=0x{:04X} usage=0x{:04X} ({}): {}",
            reg.usage_page,
            reg.usage,
            reg.label,
            if reg.ok {
                "OK".to_string()
            } else {
                format!(
                    "FAILED ({})",
                    reg.error.as_deref().unwrap_or("unknown error")
                )
            }
        );
    }
    let _ = out.flush();

    let (tx, rx): (Sender<ReaderEvent>, Receiver<ReaderEvent>) = mpsc::channel();
    let mut join_handles = Vec::new();
    for (idx, handle) in handles.iter().enumerate() {
        if let Some(h) = handle {
            let buf_len = (cols[idx].info.input_report_len as usize).max(64);
            let tx_clone = tx.clone();
            let raw = h.0 .0;
            join_handles.push(thread::spawn(move || {
                reader_loop(idx, raw, buf_len, tx_clone);
            }));
        }
    }
    drop(tx);

    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut raw_counters = RawInputCounters::default();
    let mut raw_buf: Vec<RawInputReport> = Vec::new();

    let _ = writeln!(
        out,
        "Watching for {} second(s). Read-only; press Ctrl+C to stop early.",
        seconds
    );
    let _ = out.flush();

    while Instant::now() < deadline {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                ReaderEvent::Report { idx, data } => {
                    if let Some(s) = stats.get_mut(idx) {
                        s.reports += 1;
                        s.bytes += data.len() as u64;
                    }
                    if let Some(col) = cols.get(idx) {
                        emit_report(&mut out, start, "HID", Some(col), "", &data);
                    }
                }
                ReaderEvent::Error { idx, message } => {
                    if let Some(s) = stats.get_mut(idx) {
                        s.errors += 1;
                    }
                    let _ = writeln!(
                        out,
                        "[+{:06.3}s] [HID] collection {} read error: {}",
                        start.elapsed().as_secs_f64(),
                        stats.get(idx).map(|s| s.label.as_str()).unwrap_or("?"),
                        message
                    );
                    let _ = out.flush();
                }
            }
        }

        raw_buf.clear();
        monitor.pump(&mut raw_buf, &mut raw_counters);
        for report in raw_buf.drain(..) {
            let idx = match_collection_index(&cols, &report);
            let fallback = report
                .col_label
                .clone()
                .unwrap_or_else(|| "COL??".to_string());
            match idx {
                Some(i) => {
                    if let Some(col) = cols.get(i) {
                        emit_report(
                            &mut out,
                            start,
                            "RawInput",
                            Some(col),
                            &fallback,
                            &report.data,
                        );
                    }
                }
                None => {
                    emit_report(&mut out, start, "RawInput", None, &fallback, &report.data);
                }
            }
        }

        thread::sleep(Duration::from_millis(2));
    }

    // Stop the blocked reader threads: cancel pending I/O, then close handles
    // after joining.
    for handle in handles.iter().flatten() {
        unsafe {
            let _ = CancelIoEx(handle.0, None);
        }
    }
    // Drain any events produced while cancelling so the threads can exit.
    for jh in join_handles {
        let _ = jh.join();
    }
    drop(handles);

    let _ = writeln!(
        out,
        "\nWatch summary ({} second(s), no writes performed):",
        seconds
    );
    for s in &stats {
        let _ = writeln!(
            out,
            "  {}: open={} reports={} bytes={} read_errors={}",
            s.label,
            if s.opened { "OK" } else { "FAILED" },
            s.reports,
            s.bytes,
            s.errors
        );
    }
    let _ = writeln!(
        out,
        "  RawInput total={} dji={} non_dji(excluded)={} non_hid(excluded)={}",
        raw_counters.total, raw_counters.dji, raw_counters.non_dji, raw_counters.non_hid
    );
    let _ = out.flush();

    Ok(())
}
