//! `smb-diag watch-bulk` — passive WinUSB Bulk monitor for the DJI receiver
//! data interface.
//!
//! * When the target interface (`MI_04` / `MI_06`) is not bound to WinUSB,
//!   nothing is changed and bilingual guidance is printed (exit code 0).
//! * When it is bound, Bulk IN transfers are read passively for the requested
//!   number of seconds and decoded into a readable view (receiver model,
//!   transmitter serials, battery, audio routing, unknown frames and
//!   undocumented bit changes).
//! * The only possible transmit is a single allowlisted `Get version` frame
//!   when `--allow-get-version` is given explicitly.

use std::fmt::Write as _;
use std::io::Write as _;
use std::time::{Duration, Instant};

use smb_core::mode::AudioRoutingStatus;
use smb_core::SafetyContract;
use smb_dji::bulk::{
    probe_bulk_access, render_unbound_guidance, BulkAccessStatus, BulkError, BulkInterface,
    BulkMonitor, BulkPumpSummary, BulkStep, BulkView, TxView, WinUsbBulkReader,
};
use smb_dji::duml::build_get_version_v2;

/// Bilingual message printed when no supported receiver data interface exists.
pub fn render_no_device() -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "[i] 対応する DJI レシーバーのデータインターフェースが見つかりません。"
    );
    let _ = writeln!(
        out,
        "    対象 / Targets: Standard RX (VID_2CA3, PID_4015/4115, MI_04, alt 1) または Mobile RX (VID_2CA3, PID_4011, MI_06, alt 0)"
    );
    let _ = writeln!(
        out,
        "    レシーバーを接続してから再実行してください。ドライバーは変更していません。 / Connect the receiver and retry; no driver was changed."
    );
    out
}

/// Human-readable audio routing mode.
///
/// The receiver only reports routing telemetry; the crate never changes the
/// routing itself.
pub fn audio_mode_label(status: AudioRoutingStatus) -> &'static str {
    match status {
        AudioRoutingStatus::MonoMixed => "Mono (mixed) / モノラル",
        AudioRoutingStatus::StereoIndependent => {
            "Stereo (independent channels available) / ステレオ"
        }
        AudioRoutingStatus::SafetyTrackMixed => "Safety Track (mixed) / セーフティトラック",
        AudioRoutingStatus::Unverified => "Unverified / 未確認",
    }
}

/// Format a transmitter/receiver serial, either in full or as a tail.
pub fn format_serial(serial: &str, full_serial: bool) -> String {
    if full_serial {
        return serial.to_string();
    }
    let chars: Vec<char> = serial.chars().collect();
    if chars.len() <= 4 {
        return "****".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("…{tail} (len {})", chars.len())
}

fn format_tx(label: &str, view: &TxView, full_serial: bool) -> String {
    if !view.present {
        return format!("  {label}: 未接続 / not present");
    }
    let serial = view
        .serial
        .as_deref()
        .map(|serial| format_serial(serial, full_serial))
        .unwrap_or_else(|| "(unknown)".to_string());
    let battery = match view.battery_gauge {
        Some(gauge) => format!(
            "gauge={gauge}/7 flags=0x{:02X} charging={}",
            view.battery_flags.unwrap_or(0),
            yes_no(view.charging)
        ),
        None => "n/a (v2 status not received)".to_string(),
    };
    let gain = view
        .gain_db
        .map(|gain| format!("{gain:+}dB"))
        .unwrap_or_else(|| "n/a".to_string());
    let level = view
        .audio_level
        .map(|level| level.to_string())
        .unwrap_or_else(|| "n/a".to_string());
    format!(
        "  {label}: serial={serial} | battery={battery} | gain={gain} | mute={} NC={} lowcut={} | level={level}",
        yes_no(view.muted),
        yes_no(view.noise_cancelling),
        yes_no(view.low_cut)
    )
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Render one received chunk: current view plus any newly detected unknown
/// frames and undocumented bit changes.
pub fn render_step(
    timestamp_ms: u64,
    step: &BulkStep,
    view: &BulkView,
    unknown_total: u64,
    full_serial: bool,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "[t={:.3}s] frames={} events={}",
        timestamp_ms as f64 / 1000.0,
        step.frames,
        step.events.len()
    );
    let model = view.model.label();
    let hardware = view.hardware_name.as_deref().unwrap_or("(unknown)");
    let _ = writeln!(out, "  モデル / RX model : {hardware} => {model}");
    let rx_serial = view
        .rx_serial
        .as_deref()
        .map(|serial| format_serial(serial, full_serial))
        .unwrap_or_else(|| "(unknown)".to_string());
    let _ = writeln!(out, "  RX serial        : {rx_serial}");
    let _ = writeln!(out, "{}", format_tx("TX1", &view.tx[0], full_serial));
    let _ = writeln!(out, "{}", format_tx("TX2", &view.tx[1], full_serial));
    let _ = writeln!(
        out,
        "  音声モード / Audio routing : {}",
        audio_mode_label(view.audio_routing)
    );
    let _ = writeln!(
        out,
        "  未知フレーム / unknown frames: total={unknown_total} new={} | 未文書ビット変化 / undocumented bit changes new={}",
        step.new_unknown_frames.len(),
        step.new_undocumented_changes.len()
    );
    for record in &step.new_unknown_frames {
        let _ = writeln!(
            out,
            "  [!] 未知フレーム / unknown frame: cmd_set=0x{:02X} cmd_id=0x{:02X} len={} t={}ms hex={}",
            record.cmd_set, record.cmd_id, record.len, record.timestamp_ms, record.hex
        );
    }
    for change in &step.new_undocumented_changes {
        let _ = writeln!(
            out,
            "  [!] 未文書ビット変化 / undocumented bit change: offset={} 0x{:02X} -> 0x{:02X} changed=0x{:02X} undocumented=0x{:02X} t={}ms",
            change.offset,
            change.before,
            change.after,
            change.changed_bits,
            change.undocumented_bits,
            change.timestamp_ms
        );
    }
    out
}

/// Render the final summary after a passive monitoring run.
pub fn render_summary(
    summary: &BulkPumpSummary,
    monitor: &BulkMonitor,
    seconds: u64,
    sends: u64,
    get_version_requested: bool,
) -> String {
    let tracker = monitor.tracker();
    let mut out = String::new();
    let _ = writeln!(out, "--- 監視結果 / summary ---");
    let _ = writeln!(
        out,
        "  duration={seconds}s reads={} bytes={} frames={} discarded_bytes={}",
        summary.reads,
        summary.bytes_received,
        summary.frames,
        monitor.discarded_bytes()
    );
    let _ =
        writeln!(
        out,
        "  unknown_frames={} undocumented_changes={} known_frames={} sends={sends} get_version={}",
        tracker.unknown_frame_count(),
        tracker.undocumented_changes().len(),
        tracker.known_frame_count(),
        if get_version_requested { "requested" } else { "no" }
    );
    out
}

/// Entry point for `smb-diag watch-bulk`.
pub fn run_watch_bulk(
    seconds: u64,
    allow_get_version: bool,
    full_serial: bool,
) -> Result<(), String> {
    println!("smb-diag watch-bulk (passive WinUSB Bulk monitor; read-only)");
    println!("Safety: {}", SafetyContract::STATEMENT);
    println!();

    match probe_bulk_access() {
        BulkAccessStatus::DriverNotBound(guidance) => {
            print!("{}", render_unbound_guidance(&guidance));
            println!();
            println!(
                "結果 / result: ガイダンスのみ (デバイスは開かず、ドライバーも変更していません) / guidance only (no device opened, no driver changed)"
            );
            Ok(())
        }
        BulkAccessStatus::NoSupportedDevice => {
            print!("{}", render_no_device());
            Ok(())
        }
        BulkAccessStatus::EnumerationFailed(message) => Err(format!(
            "device enumeration failed (no driver was changed): {message}"
        )),
        BulkAccessStatus::Ready(interface) => {
            run_ready(interface, seconds, allow_get_version, full_serial)
        }
    }
}

fn run_ready(
    interface: BulkInterface,
    seconds: u64,
    allow_get_version: bool,
    full_serial: bool,
) -> Result<(), String> {
    let mut reader = WinUsbBulkReader::open(&interface).map_err(|error| {
        format!(
            "could not open {} ({}): {error} (no driver was changed)",
            interface.device_instance_id,
            interface.target.label()
        )
    })?;

    println!("対象 / Target      : {}", interface.target.label());
    println!("インスタンス / Instance : {}", interface.device_instance_id);
    println!(
        "Bulk IN=0x{:02X}  Bulk OUT={}  alt setting={}",
        reader.bulk_in_pipe(),
        match reader.bulk_out_pipe() {
            Some(pipe) => format!("0x{pipe:02X}"),
            None => "none".to_string(),
        },
        reader.alternate_setting()
    );
    println!("監視時間 / Duration : {seconds}s");

    if allow_get_version {
        println!(
            "[i] --allow-get-version: 許可リスト済みの Get version (v2, 読み取り専用) を 1 回だけ送信します / sending one allowlisted read-only Get version request"
        );
        let frame = build_get_version_v2(0x0100);
        match reader.send_allowlisted(&frame) {
            Ok(written) => println!(
                "    送信 / sent {written} bytes (cmd_set=0x{:02X} cmd_id=0x{:02X})",
                frame.cmd_set(),
                frame.cmd_id()
            ),
            Err(error) => println!("    [!] 送信失敗 / send failed: {error}"),
        }
    } else {
        println!("送信なし / passive receive only (zero transmit)");
    }
    println!();

    let mut monitor = BulkMonitor::new(interface.device_instance_id.clone());
    let start = Instant::now();
    let mut stdout = std::io::stdout();
    let mut on_step = |monitor: &BulkMonitor, step: &BulkStep| {
        if step.is_notable() {
            let text = render_step(
                start.elapsed().as_millis() as u64,
                step,
                monitor.view(),
                monitor.tracker().unknown_frame_count(),
                full_serial,
            );
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
        }
    };

    let summary = reader
        .pump_passive(&mut monitor, Duration::from_secs(seconds), &mut on_step)
        .map_err(|error| describe_pump_error(&error))?;

    let sends = reader.sends();
    let text = render_summary(&summary, &monitor, seconds, sends, allow_get_version);
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
    Ok(())
}

fn describe_pump_error(error: &BulkError) -> String {
    format!("passive Bulk read failed: {error} (nothing was transmitted)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use smb_dji::bulk::{BulkInterface, BulkTarget, UsbInterfaceId, AUDIO_INTERFACE_NUMBER};
    use smb_dji::duml::{FrameParser, ReceiverModel};

    const VERRESP_DM203: &str = "55 2B 04 58 5A 02 00 01 80 00 01 00 01 44 4D 32 30 33 5F 52 58 00 00 00 00 00 00 00 00 10 05 19 63 0A 00 01 03 01 00 00 00 0E 88";
    const UNKNOWN_PROTOCOL_FRAME: &str = "55 0E 04 66 5A 02 00 09 00 5B 05 03 67 C9";
    const STATUS_2TX: &str = "55 76 04 A6 5A 02 00 00 00 5B 03 03 66 00 03 00 00 00 00 20 28 35 F4 00 00 00 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 03 00 00 00 52 00 00 00 02 01 00 00 00 1A 84 2B 04 30 00 78 00 06 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 02 02 00 00 00 1A 00 34 00 01 00 78 00 FA 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 08 47";
    const IDENTITY_2TX: &str = "55 B8 04 CE 5A 02 00 03 00 5B 03 03 A8 00 01 00 00 00 00 12 01 00 00 02 52 58 30 30 30 30 30 30 30 30 30 30 30 31 04 00 00 00 00 06 41 31 42 32 43 33 06 00 00 00 00 0C 44 4A 49 20 4D 69 63 20 4D 69 6E 69 01 01 00 00 00 12 0A 00 01 03 54 58 31 30 30 30 30 30 30 30 30 30 30 31 04 01 00 00 00 06 44 34 45 35 46 36 06 01 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 01 02 00 00 00 12 0B 00 02 04 54 58 32 30 30 30 30 30 30 30 30 30 30 31 04 02 00 00 00 06 41 37 42 38 43 39 06 02 00 00 00 0F 44 4A 49 20 4D 69 63 20 4D 69 6E 69 20 32 53 22 19";

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|token| u8::from_str_radix(token, 16).expect("valid hex token"))
            .collect()
    }

    #[test]
    fn no_device_message_is_bilingual_and_safe() {
        let text = render_no_device();
        assert!(text.contains("Standard RX"));
        assert!(text.contains("Mobile RX"));
        assert!(text.contains("MI_04"));
        assert!(text.contains("MI_06"));
        assert!(text.contains("ドライバーは変更していません"));
        assert!(text.contains("no driver was changed"));
    }

    #[test]
    fn audio_mode_labels_cover_every_routing_status() {
        assert!(audio_mode_label(AudioRoutingStatus::MonoMixed).contains("Mono"));
        assert!(audio_mode_label(AudioRoutingStatus::StereoIndependent).contains("Stereo"));
        assert!(audio_mode_label(AudioRoutingStatus::SafetyTrackMixed).contains("Safety Track"));
        assert!(audio_mode_label(AudioRoutingStatus::Unverified).contains("Unverified"));
    }

    #[test]
    fn serial_formatting_defaults_to_tail_and_can_show_full() {
        assert_eq!(format_serial("TX100000000001", false), "…0001 (len 14)");
        assert_eq!(format_serial("TX100000000001", true), "TX100000000001");
        assert_eq!(format_serial("ABC", false), "****");
        assert_eq!(format_serial("ABCD", false), "****");
        assert_eq!(format_serial("ABCDE", false), "…BCDE (len 5)");
        assert_eq!(format_serial("", false), "****");
    }

    #[test]
    fn step_rendering_shows_model_serials_battery_and_audio_mode() {
        let mut monitor = BulkMonitor::new("test-instance");
        let mut stream = hex_to_bytes(IDENTITY_2TX);
        stream.extend_from_slice(&hex_to_bytes(STATUS_2TX));
        stream.extend_from_slice(&hex_to_bytes(VERRESP_DM203));
        let step = monitor.feed(&stream, 42);
        let text = render_step(
            1234,
            &step,
            monitor.view(),
            monitor.tracker().unknown_frame_count(),
            false,
        );

        assert!(text.contains("[t=1.234s]"));
        assert!(text.contains("DM203_RX"));
        assert!(text.contains("Mic Mini 2S"));
        assert!(text.contains("TX1: serial=…0001 (len 14)"));
        assert!(text.contains("TX2: serial=…0001 (len 14)"));
        assert!(text.contains("battery=gauge="));
        assert!(text.contains("charging="));
        assert!(text.contains("Mono") || text.contains("Stereo") || text.contains("Safety Track"));
        assert!(text.contains("unknown frames: total=0 new=0"));

        let full = render_step(1234, &step, monitor.view(), 0, true);
        assert!(full.contains("serial=TX100000000001"));
        assert!(full.contains("serial=TX200000000001"));
    }

    #[test]
    fn step_rendering_reports_unknown_frames() {
        let mut monitor = BulkMonitor::new("test-instance");
        let step = monitor.feed(&hex_to_bytes(UNKNOWN_PROTOCOL_FRAME), 500);
        let text = render_step(
            2500,
            &step,
            monitor.view(),
            monitor.tracker().unknown_frame_count(),
            false,
        );
        assert!(text.contains("未知フレーム / unknown frame"));
        assert!(text.contains("cmd_set=0x5B"));
        assert!(text.contains("cmd_id=0x05"));
        assert!(text.contains("len=14"));
        assert!(text.contains("unknown frames: total=1 new=1"));
    }

    #[test]
    fn summary_rendering_includes_tracker_counts_and_sends() {
        let mut monitor = BulkMonitor::new("test-instance");
        monitor.feed(&hex_to_bytes(VERRESP_DM203), 10);
        let summary = BulkPumpSummary {
            reads: 2,
            bytes_received: 43,
            frames: 1,
            unknown_frames: 0,
            undocumented_changes: 0,
        };
        let text = render_summary(&summary, &monitor, 3, 0, false);
        assert!(text.contains("duration=3s"));
        assert!(text.contains("reads=2"));
        assert!(text.contains("bytes=43"));
        assert!(text.contains("frames=1"));
        assert!(text.contains("unknown_frames=0"));
        assert!(text.contains("undocumented_changes=0"));
        assert!(text.contains("sends=0"));
        assert!(text.contains("get_version=no"));

        let requested = render_summary(&summary, &monitor, 3, 1, true);
        assert!(requested.contains("sends=1"));
        assert!(requested.contains("get_version=requested"));
    }

    #[test]
    fn pump_errors_mention_that_nothing_was_transmitted() {
        let text = describe_pump_error(&BulkError::WinUsbCall {
            call: "WinUsb_ReadPipe",
            detail: "device removed".to_string(),
        });
        assert!(text.contains("WinUsb_ReadPipe"));
        assert!(text.contains("nothing was transmitted"));
    }

    #[test]
    fn target_and_model_labels_are_available() {
        assert!(BulkTarget::StandardRx.label().contains("MI_04"));
        assert!(BulkTarget::MobileRx.label().contains("MI_06"));
        assert_eq!(ReceiverModel::MicMini2S.label(), "DJI Mic Mini 2S");
    }

    #[test]
    fn ready_interface_construction_is_read_only_metadata() {
        let interface = BulkInterface {
            target: BulkTarget::StandardRx,
            id: UsbInterfaceId {
                vendor_id: 0x2CA3,
                product_id: 0x4015,
                mi: Some(4),
                instance: "5&2f1c3d4e&0&0004".to_string(),
            },
            device_instance_id: "USB\\VID_2CA3&PID_4015&MI_04\\5&2f1c3d4e&0&0004".to_string(),
            device_path: "\\\\?\\usb#vid_2ca3&pid_4015&mi_04#5&2f1c3d4e&0&0004#{guid}".to_string(),
            service: Some("WinUSB".to_string()),
            problem_code: None,
        };
        assert_eq!(interface.id.mi, Some(4));
        assert_ne!(interface.id.mi, Some(AUDIO_INTERFACE_NUMBER));
        // The parser stays a pure function; feeding an empty stream changes nothing.
        let mut parser = FrameParser::new();
        assert!(parser.push_bytes(&[]).is_empty());
    }
}
