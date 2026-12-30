//! Read-only DJI protocol and adapter layer for the Skydive + Dot Mic Bridge.
//!
//! * [`duml`] parses DUML v1/v2 frames, decodes the receiver's passive state
//!   pushes (TX status, identity, level, keepalive, v1 heartbeat) and the
//!   Get version response, and contains the **only** command frame builder in
//!   the workspace: [`duml::build_get_version_v2`] for the read-only Get
//!   version query. No setting write, clock sync, TX storage format or
//!   firmware command builder exists anywhere in this crate.
//! * [`adapter`] defines the OS-independent [`adapter::ReceiverAdapter`] trait
//!   and an in-memory [`adapter::MockReceiverAdapter`].
//! * [`engine`] wires the adapter to the `smb-core` identity resolver, mode
//!   gate, gesture recognizer, listening guard and an [`smb_core::target::ActionTarget`].
//!
//! Nothing in this crate writes to any device. The Windows-only [`bulk`]
//! module opens the receiver's data interface read-only through WinUSB and is
//! passive by default; its only transmit method accepts
//! [`smb_core::safety::AllowlistedCommandFrame`] values and nothing else.

#![warn(missing_docs)]

pub mod adapter;
#[cfg(windows)]
pub mod bulk;
pub mod duml;
pub mod engine;
#[cfg(windows)]
pub mod live;
