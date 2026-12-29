//! Library form of the read-only `smb-diag` diagnostics.
//!
//! The `smb-diag` binary and the `smb-app` tray application both use these
//! modules. Every probe here is strictly read-only: no writes to the DJI
//! receiver, no driver changes, no audio setting changes, and no firmware
//! operations. The generated diagnostic report contains no audio.

pub mod audio;
pub mod hid;
pub mod pnp;
pub mod rawinput;
pub mod redact;
pub mod report;
pub mod skydive;
pub mod usages;
pub mod watch;
pub mod watch_bulk;
