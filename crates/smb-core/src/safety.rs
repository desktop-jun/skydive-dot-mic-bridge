//! Type-level read-only command allowlist.
//!
//! The bridge only ever transmits one kind of frame to a DJI receiver: the
//! DUML v2 "Get version" query. Everything else (clock sync, firmware updates,
//! any setting change, TX storage format, ...) is intentionally
//! unrepresentable: the transport layer only accepts an
//! [`AllowlistedCommandFrame`] for transmission, its fields are private, and it
//! can only be constructed for a command in [`AllowedReadOnlyCommand`].
//!
//! The allowlist is fail-closed: [`is_forbidden_command_id`] reports `true` for
//! every command id pair that is not explicitly on the allowlist, including
//! unknown ids that were not known when this crate was written.

use std::fmt;

/// Read-only operations that may be performed against a receiver.
///
/// This is the complete allowlist. There is deliberately no variant for any
/// setting write, clock sync, storage format, firmware update, DFU/bootloader
/// or debug command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AllowedReadOnlyCommand {
    /// Send nothing at all; only listen to the receiver's unsolicited state
    /// pushes on the read-only input path.
    PassiveListenOnly,
    /// DUML v2 "Get version" request (frame command set `0x00`, command id
    /// `0x01`). The reply identifies the receiver hardware (`DM203_RX` /
    /// `DM303_RX`) and its firmware version.
    DumlV2GetVersion,
}

impl AllowedReadOnlyCommand {
    /// Frame-level command set byte for commands that transmit a frame.
    ///
    /// `PassiveListenOnly` never transmits, so it has no command id pair.
    pub const fn cmd_set(self) -> Option<u8> {
        match self {
            Self::PassiveListenOnly => None,
            Self::DumlV2GetVersion => Some(0x00),
        }
    }

    /// Frame-level command id byte for commands that transmit a frame.
    ///
    /// `PassiveListenOnly` never transmits, so it has no command id pair.
    pub const fn cmd_id(self) -> Option<u8> {
        match self {
            Self::PassiveListenOnly => None,
            Self::DumlV2GetVersion => Some(0x01),
        }
    }

    /// Map a frame-level `(cmd_set, cmd_id)` pair back to an allowlisted
    /// command. Returns `None` for everything that is not explicitly allowed.
    pub const fn from_command_id(cmd_set: u8, cmd_id: u8) -> Option<Self> {
        match (cmd_set, cmd_id) {
            (0x00, 0x01) => Some(Self::DumlV2GetVersion),
            _ => None,
        }
    }

    /// Whether this operation transmits no frames at all.
    pub const fn is_passive(self) -> bool {
        matches!(self, Self::PassiveListenOnly)
    }
}

impl fmt::Display for AllowedReadOnlyCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PassiveListenOnly => f.write_str("passive listen only (no transmission)"),
            Self::DumlV2GetVersion => {
                f.write_str("DUML v2 Get version (cmd_set 0x00, cmd_id 0x01)")
            }
        }
    }
}

/// Well-known dangerous or state-changing DUML commands collected during the
/// protocol research.
///
/// The pairs are `(cmd_set, cmd_id)` where the two bytes are the frame-level
/// command identifier: for v2 setting writes the frame uses command set `0x5b`
/// and command id `0x01` and carries one of the 16-bit setting ids in its
/// payload, while the individual setting ids are listed as `(0x00, low_byte)`
/// or `(0x03, low_byte)`.
///
/// This list is documentation and test data only. The allowlist does not
/// depend on it: every pair not explicitly mapped by
/// [`AllowedReadOnlyCommand::from_command_id`] is forbidden.
pub const KNOWN_FORBIDDEN_COMMANDS: &[(u8, u8, &str)] = &[
    (
        0x00,
        0x33,
        "clock sync (writes internal-recording timestamps)",
    ),
    (
        0x00,
        0x07,
        "TX internal storage format (irreversible data loss)",
    ),
    (0x5b, 0x01, "generic setting-write command set"),
    (0x00, 0x37, "noise-cancelling mode"),
    (0x00, 0x38, "noise-cancelling enable"),
    (0x00, 0x0f, "noise-cancelling toggle permission"),
    (0x00, 0x03, "low cut"),
    (0x03, 0x03, "low cut (alternate command set)"),
    (0x00, 0x0a, "microphone LEDs"),
    (0x03, 0x0a, "microphone LEDs (alternate command set)"),
    (0x00, 0x10, "auto power off"),
    (0x00, 0x08, "audio channel mode (mono / stereo / 4-channel)"),
    (0x00, 0x21, "safety track"),
    (0x00, 0x1e, "clip limiter"),
    (0x00, 0x20, "camera power"),
    (0x00, 0x23, "plug-free speaker"),
    (0x00, 0x39, "transmitter / receiver gain"),
    (0x00, 0x26, "monitoring gain"),
    (0x00, 0x27, "lossless audio"),
    (0x00, 0x09, "mute"),
    (0x00, 0x02, "internal recording start / stop"),
    (0x00, 0x0b, "button recording"),
    (0x00, 0x04, "vibration"),
    (0x00, 0x0c, "32-bit float recording"),
    (0x00, 0x2a, "loop recording"),
    (0x00, 0x2b, "low-battery auto recording"),
    (0x00, 0x2e, "record on power-on"),
    (0x00, 0x24, "clipping control"),
    (0x00, 0x2c, "loudness balance"),
    (0x00, 0x29, "voice tone"),
];

/// Report whether the command identified by the frame-level `(cmd_set,
/// cmd_id)` bytes must never be sent by this workspace.
///
/// The check is fail-closed: it returns `false` only for the single pair that
/// maps to an allowlisted frame-transmitting command (currently only DUML v2
/// Get version, `(0x00, 0x01)`). Every known dangerous command
/// ([`KNOWN_FORBIDDEN_COMMANDS`]), every setting write, every firmware / DFU
/// command and every unknown future command returns `true`.
///
/// Device-to-host pushes such as `(0x5b, 0x03)` are not commands and must
/// never be transmitted by the host; they also return `true` here.
pub const fn is_forbidden_command_id(cmd_set: u8, cmd_id: u8) -> bool {
    !matches!(
        AllowedReadOnlyCommand::from_command_id(cmd_set, cmd_id),
        Some(command) if !command.is_passive()
    )
}

/// A fully encoded frame that carries an allowlisted read-only command.
///
/// The fields are private and the only constructor is [`Self::new`], which
/// checks that the command is an allowlisted, frame-transmitting command and
/// that the supplied command id pair matches it exactly. Receiver adapters
/// accept nothing else for transmission, so a frame carrying a setting write,
/// clock sync, storage format or firmware command cannot be constructed in
/// safe Rust outside this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowlistedCommandFrame {
    command: AllowedReadOnlyCommand,
    cmd_set: u8,
    cmd_id: u8,
    bytes: Vec<u8>,
}

impl AllowlistedCommandFrame {
    /// Wrap `bytes` as a transmittable frame.
    ///
    /// Returns `None` when:
    /// - `command` is passive ([`AllowedReadOnlyCommand::PassiveListenOnly`])
    ///   and therefore must not transmit anything,
    /// - `(cmd_set, cmd_id)` is not an allowlisted frame-transmitting command,
    /// - `(cmd_set, cmd_id)` does not match the `command` variant.
    ///
    /// The byte encoding itself is produced and verified by the protocol crate
    /// (`smb-dji`); this constructor enforces the command identity.
    pub fn new(
        command: AllowedReadOnlyCommand,
        cmd_set: u8,
        cmd_id: u8,
        bytes: Vec<u8>,
    ) -> Option<Self> {
        if command.is_passive() {
            return None;
        }
        if command.cmd_set() != Some(cmd_set) || command.cmd_id() != Some(cmd_id) {
            return None;
        }
        if AllowedReadOnlyCommand::from_command_id(cmd_set, cmd_id) != Some(command) {
            return None;
        }
        Some(Self {
            command,
            cmd_set,
            cmd_id,
            bytes,
        })
    }

    /// The allowlisted command carried by this frame.
    pub const fn command(&self) -> AllowedReadOnlyCommand {
        self.command
    }

    /// Frame-level command set byte.
    pub const fn cmd_set(&self) -> u8 {
        self.cmd_set
    }

    /// Frame-level command id byte.
    pub const fn cmd_id(&self) -> u8 {
        self.cmd_id
    }

    /// Encoded frame bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consume the wrapper and return the encoded frame bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_contains_only_expected_frame_commands() {
        assert_eq!(
            AllowedReadOnlyCommand::DumlV2GetVersion.cmd_set(),
            Some(0x00)
        );
        assert_eq!(
            AllowedReadOnlyCommand::DumlV2GetVersion.cmd_id(),
            Some(0x01)
        );
        assert_eq!(
            AllowedReadOnlyCommand::from_command_id(0x00, 0x01),
            Some(AllowedReadOnlyCommand::DumlV2GetVersion)
        );
        assert!(AllowedReadOnlyCommand::PassiveListenOnly.is_passive());
        assert_eq!(AllowedReadOnlyCommand::PassiveListenOnly.cmd_set(), None);
        assert_eq!(AllowedReadOnlyCommand::PassiveListenOnly.cmd_id(), None);
    }

    #[test]
    fn dangerous_commands_are_forbidden() {
        for &(cmd_set, cmd_id, description) in KNOWN_FORBIDDEN_COMMANDS {
            assert!(
                is_forbidden_command_id(cmd_set, cmd_id),
                "{description} ({cmd_set:#04x}/{cmd_id:#04x}) must be forbidden"
            );
        }
        assert!(is_forbidden_command_id(0x00, 0x33)); // clock sync
        assert!(is_forbidden_command_id(0x00, 0x07)); // TX storage format
        assert!(is_forbidden_command_id(0x5b, 0x01)); // settings write
    }

    #[test]
    fn allowlist_is_fail_closed_for_unknown_commands() {
        assert!(!is_forbidden_command_id(0x00, 0x01));
        // Unknown / future commands are forbidden by default.
        for (cmd_set, cmd_id) in [
            (0x00, 0x00),
            (0x00, 0x99),
            (0x01, 0x00),
            (0x5b, 0x00),
            (0x5b, 0x02),
            (0x5b, 0x03),
            (0x5b, 0x04),
            (0xff, 0xff),
        ] {
            assert!(
                is_forbidden_command_id(cmd_set, cmd_id),
                "pair {cmd_set:#04x}/{cmd_id:#04x} must fail closed"
            );
        }
    }

    #[test]
    fn allowlisted_frame_accepts_only_matching_allowlisted_command() {
        let bytes = vec![0x55, 0x0d];
        let frame = AllowlistedCommandFrame::new(
            AllowedReadOnlyCommand::DumlV2GetVersion,
            0x00,
            0x01,
            bytes.clone(),
        )
        .expect("Get version is allowlisted");
        assert_eq!(frame.command(), AllowedReadOnlyCommand::DumlV2GetVersion);
        assert_eq!(frame.cmd_set(), 0x00);
        assert_eq!(frame.cmd_id(), 0x01);
        assert_eq!(frame.bytes(), &bytes[..]);
        assert_eq!(frame.into_bytes(), bytes);
    }

    #[test]
    fn allowlisted_frame_rejects_non_allowlisted_or_mismatched_ids() {
        // Command identity mismatch for an allowlisted command.
        assert!(AllowlistedCommandFrame::new(
            AllowedReadOnlyCommand::DumlV2GetVersion,
            0x00,
            0x33,
            vec![]
        )
        .is_none());
        assert!(AllowlistedCommandFrame::new(
            AllowedReadOnlyCommand::DumlV2GetVersion,
            0x5b,
            0x01,
            vec![]
        )
        .is_none());
        // Passive listening never transmits.
        assert!(AllowlistedCommandFrame::new(
            AllowedReadOnlyCommand::PassiveListenOnly,
            0x00,
            0x01,
            vec![]
        )
        .is_none());
        assert!(AllowlistedCommandFrame::new(
            AllowedReadOnlyCommand::PassiveListenOnly,
            0x00,
            0x00,
            vec![]
        )
        .is_none());
    }
}
