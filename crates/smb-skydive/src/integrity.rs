//! Integrity levels of this process and of `Skydive.exe`.
//!
//! `Skydive.exe` ships with the `uiAccess` capability and was measured on a
//! real machine at **High** integrity with `TokenUIAccess = 1`. Windows UIPI
//! stops a lower-integrity UI Automation client from reaching its XAML
//! provider, so a medium-integrity reader sees one bare window element and
//! nothing else. Comparing the two integrity levels is what lets the
//! classifier say "blocked by the integrity barrier" instead of "no marker".
//!
//! Everything here is a token query (`TOKEN_QUERY` on a process opened with
//! `PROCESS_QUERY_LIMITED_INFORMATION`); nothing is changed.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Mandatory integrity RID of a medium-integrity process.
pub const INTEGRITY_MEDIUM: u32 = 0x2000;
/// Mandatory integrity RID of a high-integrity process.
pub const INTEGRITY_HIGH: u32 = 0x3000;

/// Human-readable name of an integrity RID.
pub fn integrity_name(rid: u32) -> &'static str {
    match rid {
        0x0000..=0x0FFF => "Untrusted",
        0x1000..=0x1FFF => "Low",
        0x2000..=0x2FFF => "Medium",
        0x3000..=0x3FFF => "High",
        _ => "System",
    }
}

/// What was read about the integrity of this process and of `Skydive.exe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IntegrityInfo {
    /// Integrity RID of this process, when it could be read.
    pub own_rid: Option<u32>,
    /// Highest integrity RID among the `Skydive.exe` processes, when readable.
    pub target_rid: Option<u32>,
    /// Whether a `Skydive.exe` token carries the UIAccess flag.
    pub target_ui_access: Option<bool>,
    /// Whether `Skydive.exe` runs as the same user as this process.
    /// `Some(false)` after an "over the shoulder" elevation with another
    /// account's credentials.
    pub same_user: Option<bool>,
}

impl IntegrityInfo {
    /// True only when both levels were read and `Skydive.exe` is higher.
    pub fn target_is_higher(&self) -> bool {
        matches!((self.own_rid, self.target_rid), (Some(own), Some(target)) if target > own)
    }

    /// True when this process is known to run as a different user.
    pub fn different_user(&self) -> bool {
        self.same_user == Some(false)
    }
}

fn describe(rid: Option<u32>) -> String {
    match rid {
        Some(rid) => format!("{} (0x{rid:04X})", integrity_name(rid)),
        None => "unreadable".to_string(),
    }
}

impl fmt::Display for IntegrityInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "this process: {}, Skydive.exe: {}",
            describe(self.own_rid),
            describe(self.target_rid)
        )?;
        if let Some(ui_access) = self.target_ui_access {
            write!(f, ", Skydive.exe UIAccess: {ui_access}")?;
        }
        if let Some(same_user) = self.same_user {
            write!(f, ", same user: {same_user}")?;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        EqualSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
        TokenIntegrityLevel, TokenUIAccess, TokenUser, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::{cache_key, IntegrityInfo};

    /// A token handle opened for `TOKEN_QUERY`, closed on drop.
    struct QueryToken(HANDLE);

    impl Drop for QueryToken {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    impl QueryToken {
        unsafe fn of_current_process() -> Option<Self> {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
            Some(Self(token))
        }

        unsafe fn of_process(process_id: u32) -> Option<Self> {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
            let mut token = HANDLE::default();
            let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
            let _ = CloseHandle(process);
            opened.ok()?;
            Some(Self(token))
        }

        unsafe fn integrity_rid(&self) -> Option<u32> {
            // u64 storage keeps the buffer aligned for the structure.
            let mut buffer = [0u64; 16];
            let mut returned = 0u32;
            GetTokenInformation(
                self.0,
                TokenIntegrityLevel,
                Some(buffer.as_mut_ptr() as *mut c_void),
                std::mem::size_of_val(&buffer) as u32,
                &mut returned,
            )
            .ok()?;
            let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let sid = label.Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return None;
            }
            Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }

        unsafe fn ui_access(&self) -> Option<bool> {
            let mut value = 0u32;
            let mut returned = 0u32;
            GetTokenInformation(
                self.0,
                TokenUIAccess,
                Some(&mut value as *mut u32 as *mut c_void),
                4,
                &mut returned,
            )
            .ok()?;
            Some(value != 0)
        }

        unsafe fn same_user_as(&self, other: &QueryToken) -> Option<bool> {
            let mut first = [0u64; 16];
            let mut second = [0u64; 16];
            let mut returned = 0u32;
            for (token, buffer) in [(self, &mut first), (other, &mut second)] {
                GetTokenInformation(
                    token.0,
                    TokenUser,
                    Some(buffer.as_mut_ptr() as *mut c_void),
                    std::mem::size_of_val(buffer) as u32,
                    &mut returned,
                )
                .ok()?;
            }
            let first_user = &*(first.as_ptr() as *const TOKEN_USER);
            let second_user = &*(second.as_ptr() as *const TOKEN_USER);
            Some(EqualSid(first_user.User.Sid, second_user.User.Sid).is_ok())
        }
    }

    /// Read the integrity of this process and of the given `Skydive.exe`
    /// processes. Read-only token queries; unreadable values stay `None`.
    pub fn read_integrity(process_ids: &[u32]) -> IntegrityInfo {
        // SAFETY: token queries on this process only.
        let own = unsafe { QueryToken::of_current_process() };
        // SAFETY: as above.
        let own_rid = own
            .as_ref()
            .and_then(|token| unsafe { token.integrity_rid() });
        read_targets(own.as_ref(), own_rid, process_ids)
    }

    /// Token queries on the given `Skydive.exe` processes, compared with the
    /// already opened token of this process.
    fn read_targets(
        own: Option<&QueryToken>,
        own_rid: Option<u32>,
        process_ids: &[u32],
    ) -> IntegrityInfo {
        let mut info = IntegrityInfo {
            own_rid,
            ..IntegrityInfo::default()
        };
        // SAFETY: read-only token queries; every handle is closed on drop.
        unsafe {
            for &process_id in process_ids {
                let Some(target) = QueryToken::of_process(process_id) else {
                    continue;
                };
                if let Some(rid) = target.integrity_rid() {
                    info.target_rid = Some(info.target_rid.map_or(rid, |seen| seen.max(rid)));
                }
                if let Some(ui_access) = target.ui_access() {
                    info.target_ui_access =
                        Some(info.target_ui_access.unwrap_or(false) || ui_access);
                }
                if let Some(same) = own.and_then(|own| own.same_user_as(&target)) {
                    // One process of another user is enough to refuse.
                    info.same_user = Some(info.same_user.unwrap_or(true) && same);
                }
            }
        }
        info
    }

    /// [`read_integrity`] with the answers that cannot change kept between
    /// calls.
    ///
    /// The token of this process is opened once and its integrity level and
    /// UIAccess flag are read once. The answer for `Skydive.exe` is kept for
    /// as long as the set of its process ids stays the same, so a periodic
    /// reader does not open the processes again on every read. An answer in
    /// which something could not be read is never kept.
    pub struct IntegrityCache {
        own: Option<QueryToken>,
        own_rid: Option<u32>,
        own_ui_access: Option<bool>,
        last: RefCell<Option<(Vec<u32>, IntegrityInfo)>>,
    }

    impl Default for IntegrityCache {
        fn default() -> Self {
            Self::new()
        }
    }

    impl IntegrityCache {
        /// Open the token of this process and read its fixed properties.
        pub fn new() -> Self {
            // SAFETY: token queries on this process only.
            unsafe {
                let own = QueryToken::of_current_process();
                let own_rid = own.as_ref().and_then(|token| token.integrity_rid());
                let own_ui_access = own.as_ref().and_then(|token| token.ui_access());
                Self {
                    own,
                    own_rid,
                    own_ui_access,
                    last: RefCell::new(None),
                }
            }
        }

        /// Whether this process carries the UIAccess flag (`None` when the
        /// token could not be read).
        pub fn own_ui_access(&self) -> Option<bool> {
            self.own_ui_access
        }

        /// Integrity of this process and of the given `Skydive.exe`
        /// processes; see the type documentation for what is kept.
        pub fn read(&self, process_ids: &[u32]) -> IntegrityInfo {
            let key = cache_key(process_ids);
            if let Some((cached_key, info)) = self.last.borrow().as_ref() {
                if *cached_key == key {
                    return *info;
                }
            }
            let info = read_targets(self.own.as_ref(), self.own_rid, process_ids);
            let complete = !key.is_empty()
                && info.own_rid.is_some()
                && info.target_rid.is_some()
                && info.same_user.is_some();
            *self.last.borrow_mut() = complete.then_some((key, info));
            info
        }
    }
}

/// The process id set a cached integrity answer belongs to: sorted and
/// without duplicates, so the enumeration order does not matter.
#[cfg_attr(not(windows), allow(dead_code))]
fn cache_key(process_ids: &[u32]) -> Vec<u32> {
    let mut key = process_ids.to_vec();
    key.sort_unstable();
    key.dedup();
    key
}

/// Whether UI Automation should not be attempted at all.
///
/// Windows UIPI stops a lower-integrity client from reaching the UI of a
/// higher-integrity process, and asking anyway only costs seconds of
/// time-outs (measured: more than 4 s per read of a High `Skydive.exe` from a
/// Medium process). The one exception is a client that itself carries the
/// UIAccess flag. When a level is unknown nothing is assumed and the read is
/// attempted.
pub fn uia_out_of_reach(integrity: &IntegrityInfo, own_ui_access: Option<bool>) -> bool {
    integrity.target_is_higher() && own_ui_access != Some(true)
}

#[cfg(windows)]
pub use windows_impl::{read_integrity, IntegrityCache};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higher_is_claimed_only_when_both_levels_were_read() {
        let medium_vs_high = IntegrityInfo {
            own_rid: Some(INTEGRITY_MEDIUM),
            target_rid: Some(INTEGRITY_HIGH),
            ..IntegrityInfo::default()
        };
        assert!(medium_vs_high.target_is_higher());

        let same = IntegrityInfo {
            own_rid: Some(INTEGRITY_HIGH),
            target_rid: Some(INTEGRITY_HIGH),
            ..IntegrityInfo::default()
        };
        assert!(!same.target_is_higher());

        let unreadable = IntegrityInfo {
            own_rid: Some(INTEGRITY_MEDIUM),
            target_rid: None,
            ..IntegrityInfo::default()
        };
        assert!(!unreadable.target_is_higher());
        assert!(!IntegrityInfo::default().target_is_higher());
    }

    #[test]
    fn a_different_user_is_reported_only_when_it_was_confirmed() {
        assert!(!IntegrityInfo::default().different_user());
        let other = IntegrityInfo {
            same_user: Some(false),
            ..IntegrityInfo::default()
        };
        assert!(other.different_user());
    }

    #[test]
    fn uia_is_out_of_reach_only_for_a_higher_target_without_own_ui_access() {
        let blocked = IntegrityInfo {
            own_rid: Some(INTEGRITY_MEDIUM),
            target_rid: Some(INTEGRITY_HIGH),
            ..IntegrityInfo::default()
        };
        assert!(uia_out_of_reach(&blocked, Some(false)));
        assert!(uia_out_of_reach(&blocked, None));
        // A UIAccess client is allowed through the barrier.
        assert!(!uia_out_of_reach(&blocked, Some(true)));

        let equal = IntegrityInfo {
            own_rid: Some(INTEGRITY_HIGH),
            target_rid: Some(INTEGRITY_HIGH),
            ..IntegrityInfo::default()
        };
        assert!(!uia_out_of_reach(&equal, Some(false)));
        // Unreadable levels: nothing is assumed, the read is attempted.
        assert!(!uia_out_of_reach(&IntegrityInfo::default(), None));
    }

    #[test]
    fn the_cache_key_ignores_order_and_duplicates() {
        assert_eq!(cache_key(&[7, 3, 7, 5]), vec![3, 5, 7]);
        assert_eq!(cache_key(&[3, 5, 7]), cache_key(&[7, 5, 3]));
        assert!(cache_key(&[]).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn the_cache_answers_like_an_uncached_read_of_this_process() {
        let own_pid = std::process::id();
        let cache = IntegrityCache::new();
        let direct = read_integrity(&[own_pid]);
        let first = cache.read(&[own_pid]);
        let second = cache.read(&[own_pid]);
        assert_eq!(first, direct);
        assert_eq!(second, direct);
        assert_eq!(first.same_user, Some(true));
        assert!(!first.target_is_higher());
        // Nothing is kept for "no process".
        assert_eq!(cache.read(&[]).target_rid, None);
        assert_eq!(cache.read(&[own_pid]), direct);
    }

    #[test]
    fn display_names_the_levels() {
        let info = IntegrityInfo {
            own_rid: Some(INTEGRITY_MEDIUM),
            target_rid: Some(INTEGRITY_HIGH),
            target_ui_access: Some(true),
            same_user: Some(true),
        };
        let text = info.to_string();
        assert!(text.contains("Medium (0x2000)"), "{text}");
        assert!(text.contains("High (0x3000)"), "{text}");
        assert!(text.contains("UIAccess: true"), "{text}");
        assert_eq!(integrity_name(0x2100), "Medium");
    }
}
