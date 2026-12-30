//! `smb-diag` — read-only diagnostics for the Skydive + Dot Mic Bridge.
//!
//! This binary never writes to the DJI receiver, never changes Windows
//! drivers or audio settings, and never performs firmware operations. It only
//! enumerates HID collections, PnP nodes, audio endpoints, Raw Input events,
//! UI Automation trees, and passively reads the receiver's WinUSB Bulk IN
//! endpoint (`watch-bulk`).

use smb_diag::{audio, hid, pnp, report, skydive, watch, watch_bulk};

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

use smb_core::SafetyContract;

#[derive(Parser, Debug)]
#[command(
    name = "smb-diag",
    version,
    about = "Read-only diagnostics for the DJI Wireless Mic Rx and Skydive",
    long_about = "smb-diag is a strictly read-only diagnostic CLI for the Skydive + Dot Mic Bridge.\nIt never sends commands to the DJI device, never changes drivers or audio settings,\nand never performs firmware operations."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Probe DJI HID collections, PnP device states and Windows capture endpoints (read-only)
    Probe,
    /// Monitor DJI HID collections and Windows Raw Input (read-only)
    WatchHid {
        /// Number of seconds to monitor
        #[arg(long, default_value_t = 30)]
        seconds: u64,
    },
    /// Inspect a running Skydive.exe process and dump its UI Automation tree (read-only)
    ProbeSkydive,
    /// Passively monitor the DJI receiver Bulk interface via WinUSB (read-only, no driver changes)
    WatchBulk {
        /// Number of seconds to monitor
        #[arg(long, default_value_t = 30)]
        seconds: u64,
        /// Send one allowlisted read-only Get version (v2) request before monitoring
        #[arg(long)]
        allow_get_version: bool,
        /// Show full serial numbers instead of the masked tail
        #[arg(long)]
        full_serial: bool,
    },
    /// Export probe results as an anonymised JSON report for GitHub issues
    ExportReport {
        /// Write the JSON report to this file instead of stdout
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Commands::Probe => run_probe(),
        Commands::WatchHid { seconds } => watch::run_watch(seconds),
        Commands::ProbeSkydive => run_probe_skydive(),
        Commands::WatchBulk {
            seconds,
            allow_get_version,
            full_serial,
        } => watch_bulk::run_watch_bulk(seconds, allow_get_version, full_serial),
        Commands::ExportReport { out } => report::export_report(out.as_deref()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_probe() -> Result<(), String> {
    println!("smb-diag probe (read-only)");
    println!("Safety: {}", SafetyContract::STATEMENT);
    println!();

    match hid::probe_hid() {
        Ok(infos) => print!("{}", hid::render_hid(&infos)),
        Err(e) => println!("DJI HID collections (VID 0x2CA3): ERROR: {e}"),
    }
    println!();

    match pnp::probe_pnp() {
        Ok(probe) => print!("{}", pnp::render_pnp(&probe)),
        Err(e) => println!("PnP devices (VID_2CA3): ERROR: {e}"),
    }
    println!();

    match audio::probe_audio() {
        Ok(probe) => print!("{}", audio::render_audio(&probe)),
        Err(e) => println!("Windows audio capture endpoints: ERROR: {e}"),
    }

    Ok(())
}

fn run_probe_skydive() -> Result<(), String> {
    let probe = skydive::probe_skydive();
    print!("{}", skydive::render_skydive(&probe));
    Ok(())
}
