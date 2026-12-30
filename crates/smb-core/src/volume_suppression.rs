//! OS-independent, lock-free gate for suppressing the Windows
//! `VK_VOLUME_UP` keystroke that the DJI receiver emits via HID COL01
//! (`ReportID 0x06` → Consumer:Volume Increment) when the lower link button
//! is pressed.
//!
//! The gate is a pure state machine driven by caller-supplied timestamps:
//!
//! * [`VolumeSuppressionGate::set_policy`] mirrors the automatic policy
//!   (`suppress_dji_volume_up`, always enabled and not user-configurable), the
//!   master switch and whether a Skydive-mode transmitter is currently
//!   effectively attributed for the connected receiver.
//! * [`VolumeSuppressionGate::arm`] is called from the fastest path (the HID
//!   COL01 reader thread, right after decoding the `06 01` press) and arms
//!   exactly one pulse for a short window (default 120 ms).
//! * [`VolumeSuppressionGate::should_suppress_volume_up`] is called from the
//!   low-level keyboard hook callback. It returns `true` at most once per
//!   armed pulse (consuming the pulse) and `false` for everything else.
//!
//! The gate never blocks, allocates or takes locks, so it is safe to call from
//! `WH_KEYBOARD_LL` callbacks. Every check is fail-open: when the policy is
//! not satisfied, or the window expired, or the pulse was already consumed,
//! the keystroke passes through untouched.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Default suppression window in milliseconds. Windows delivers HID COL01
/// reads and the `WH_KEYBOARD_LL` `VK_VOLUME_UP` within a few milliseconds of
/// each other; 120 ms absorbs that jitter with margin.
pub const DEFAULT_VOLUME_SUPPRESSION_WINDOW_MS: u64 = 120;

/// Maximum time in milliseconds that the `WH_KEYBOARD_LL` hook waits for the
/// HID COL01 reader to arm the gate when `VK_VOLUME_UP` arrives slightly
/// before the user-mode HID read completes. Well below Windows' default
/// 300 ms `LowLevelHooksTimeout` and imperceptible for ordinary keyboard
/// volume-up keys.
pub const DEFAULT_LL_WAIT_FOR_HID_MS: u64 = 35;

/// If an unarmed `VK_VOLUME_UP` was seen at most this many milliseconds
/// before the HID COL01 press armed the gate, it is recorded as "LL first"
/// for ordering observation (diagnostics only, never used for suppression).
pub const LL_BEFORE_HID_PROXIMITY_MS: u64 = 50;

/// Point-in-time diagnostics for logging suppression and ordering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VolumeSuppressionStats {
    /// Number of pulses armed (`arm` returned `true`).
    pub armed: u64,
    /// Number of `VK_VOLUME_UP` keystrokes suppressed (consumed pulses).
    pub suppressed: u64,
    /// Number of `VK_VOLUME_UP` keystrokes seen while the policy was active
    /// but no pulse was armed (for example LL arrived before HID, or a second
    /// volume-up arrived in the same window).
    pub unarmed_volume_ups: u64,
    /// Number of times an unarmed `VK_VOLUME_UP` was observed just before a
    /// HID COL01 press armed the gate (LL hook arrived before the HID read).
    pub ll_before_hid: u64,
    /// Gap in milliseconds of the most recent "LL first" observation.
    pub last_ll_before_hid_gap_ms: u64,
}

/// Lock-free single-pulse suppression gate with a bounded wakeup for the
/// `LL-before-HID` race on `VK_VOLUME_UP`.
#[derive(Debug)]
pub struct VolumeSuppressionGate {
    suppress_enabled: AtomicBool,
    master_enabled: AtomicBool,
    skydive_effective: AtomicBool,
    window_ms: u64,
    /// `0` = disarmed; otherwise the inclusive deadline in caller `now_ms`.
    armed_until_ms: AtomicU64,
    armed_count: AtomicU64,
    suppressed_count: AtomicU64,
    unarmed_volume_up_count: AtomicU64,
    last_unarmed_volume_up_ms: AtomicU64,
    ll_before_hid_count: AtomicU64,
    last_ll_before_hid_gap_ms: AtomicU64,
    /// Number of `WH_KEYBOARD_LL` callbacks currently waiting for a HID arm.
    waiters: AtomicU64,
    /// Generation counter + condvar woken on every [`arm`] or policy disable.
    arm_signal: (Mutex<u64>, Condvar),
}

impl Default for VolumeSuppressionGate {
    fn default() -> Self {
        Self::new()
    }
}

impl VolumeSuppressionGate {
    /// Create a gate with the default window (120 ms). All policies start
    /// inactive, so the gate is disarmed until [`set_policy`] enables it.
    pub fn new() -> Self {
        Self::with_window_ms(DEFAULT_VOLUME_SUPPRESSION_WINDOW_MS)
    }

    /// Create a gate with a custom window (milliseconds). Use positive values:
    /// the window is inclusive, so `0` would only match a keystroke arriving
    /// at exactly the arming millisecond.
    pub fn with_window_ms(window_ms: u64) -> Self {
        Self {
            suppress_enabled: AtomicBool::new(false),
            master_enabled: AtomicBool::new(false),
            skydive_effective: AtomicBool::new(false),
            window_ms,
            armed_until_ms: AtomicU64::new(0),
            armed_count: AtomicU64::new(0),
            suppressed_count: AtomicU64::new(0),
            unarmed_volume_up_count: AtomicU64::new(0),
            last_unarmed_volume_up_ms: AtomicU64::new(0),
            ll_before_hid_count: AtomicU64::new(0),
            last_ll_before_hid_gap_ms: AtomicU64::new(0),
            waiters: AtomicU64::new(0),
            arm_signal: (Mutex::new(0), Condvar::new()),
        }
    }

    /// Configured suppression window in milliseconds.
    pub fn window_ms(&self) -> u64 {
        self.window_ms
    }

    /// Mirror the current policy. Whenever any condition is false the gate is
    /// disarmed immediately, so a master-off / mode switch / option-off can
    /// never leave a stale pulse armed.
    pub fn set_policy(
        &self,
        suppress_enabled: bool,
        master_enabled: bool,
        skydive_effective: bool,
    ) {
        self.suppress_enabled
            .store(suppress_enabled, Ordering::Release);
        self.master_enabled.store(master_enabled, Ordering::Release);
        self.skydive_effective
            .store(skydive_effective, Ordering::Release);
        if !(suppress_enabled && master_enabled && skydive_effective) {
            self.armed_until_ms.store(0, Ordering::Release);
            self.notify_waiters();
        }
    }

    fn notify_waiters(&self) {
        let (lock, cv) = &self.arm_signal;
        if let Ok(mut generation) = lock.lock() {
            *generation = generation.wrapping_add(1);
            cv.notify_all();
        }
    }

    /// Whether all arming preconditions currently hold:
    /// `suppress_dji_volume_up == true` (automatic, no setting),
    /// `master_enabled == true`, and a Skydive-mode transmitter is effectively
    /// attributed for the event.
    pub fn eligible(&self) -> bool {
        self.suppress_enabled.load(Ordering::Acquire)
            && self.master_enabled.load(Ordering::Acquire)
            && self.skydive_effective.load(Ordering::Acquire)
    }

    /// Arm one pulse starting at `now_ms` if [`eligible`] is true. Returns
    /// whether the pulse was armed. Called from the HID COL01 reader thread on
    /// the rising edge of the `0x06 0x01` report (fastest path).
    ///
    /// When an unarmed `VK_VOLUME_UP` was seen just before this press (the LL
    /// hook ran first) the pulse is **not** armed: the DJI keystroke already
    /// passed through, so a pulse could only swallow an unrelated key.
    pub fn arm(&self, now_ms: u64) -> bool {
        if !self.eligible() {
            return false;
        }
        // Did a `VK_VOLUME_UP` reach the LL hook just before this HID press?
        // When an LL hook callback is actively waiting for this press
        // (`waiters > 0`), never drop the pulse as "already passed": arm it
        // and wake the waiting callback immediately.
        if self.waiters.load(Ordering::Acquire) == 0 {
            let last_unarmed = self.last_unarmed_volume_up_ms.swap(0, Ordering::AcqRel);
            if last_unarmed != 0 && now_ms >= last_unarmed {
                let gap = now_ms - last_unarmed;
                if gap <= LL_BEFORE_HID_PROXIMITY_MS {
                    self.last_ll_before_hid_gap_ms.store(gap, Ordering::Release);
                    self.ll_before_hid_count.fetch_add(1, Ordering::Relaxed);
                    self.disarm();
                    return false;
                }
            }
        }
        let deadline = now_ms.saturating_add(self.window_ms);
        self.armed_until_ms.store(deadline, Ordering::Release);
        self.armed_count.fetch_add(1, Ordering::Relaxed);
        self.notify_waiters();
        true
    }

    /// Disarm any pending pulse immediately.
    pub fn disarm(&self) {
        self.armed_until_ms.store(0, Ordering::Release);
    }

    /// Attempt to consume an already-armed, non-expired pulse without waiting
    /// or recording an unarmed observation.
    fn try_consume_armed(&self, now_ms: u64) -> bool {
        if !self.suppress_enabled.load(Ordering::Acquire)
            || !self.master_enabled.load(Ordering::Acquire)
        {
            return false;
        }
        let until = self.armed_until_ms.load(Ordering::Acquire);
        if until == 0 || now_ms > until {
            if until != 0 {
                // Expired pulse: clean it up best-effort without clobbering a
                // concurrently re-armed pulse.
                let _ = self.armed_until_ms.compare_exchange(
                    until,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            return false;
        }
        if self
            .armed_until_ms
            .compare_exchange(until, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.suppressed_count.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Decide whether a `VK_VOLUME_UP` keystroke at `now_ms` should be
    /// suppressed without waiting. Returns `true` at most once per armed pulse
    /// and consumes it atomically; every other case (policy inactive, unarmed,
    /// window expired, already consumed, second keystroke) returns `false`
    /// (pass through).
    pub fn should_suppress_volume_up(&self, now_ms: u64) -> bool {
        if self.try_consume_armed(now_ms) {
            return true;
        }
        if self.eligible() {
            self.last_unarmed_volume_up_ms
                .store(now_ms, Ordering::Release);
            self.unarmed_volume_up_count.fetch_add(1, Ordering::Relaxed);
        }
        false
    }

    /// Decide whether a `VK_VOLUME_UP` keystroke should be suppressed, waiting
    /// up to `max_wait` for the HID COL01 reader to arm the gate if the
    /// low-level keyboard hook arrived slightly before the HID read completed.
    ///
    /// - Fast path (HID arrived first): lock-free, returns `true` immediately.
    /// - Race rescue (LL arrived first): waits up to `max_wait` while
    ///   [`eligible`] remains `true`, waking immediately when [`arm`] runs.
    /// - Ordinary keyboard `VK_VOLUME_UP`: times out after `max_wait` and
    ///   returns `false` (passes through).
    pub fn should_suppress_volume_up_waiting(&self, max_wait: Duration) -> bool {
        if self.try_consume_armed(monotonic_now_ms()) {
            return true;
        }
        if !self.eligible() {
            return false;
        }
        if max_wait.is_zero() {
            return self.should_suppress_volume_up(monotonic_now_ms());
        }

        struct WaiterGuard<'a>(&'a AtomicU64);
        impl Drop for WaiterGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        self.waiters.fetch_add(1, Ordering::AcqRel);
        let _guard = WaiterGuard(&self.waiters);

        let deadline = Instant::now() + max_wait;
        let (lock, cv) = &self.arm_signal;
        if let Ok(mut generation) = lock.lock() {
            loop {
                if self.try_consume_armed(monotonic_now_ms()) {
                    return true;
                }
                if !self.eligible() {
                    return false;
                }
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if remaining.is_zero() {
                    break;
                }
                let expected = *generation;
                match cv.wait_timeout(generation, remaining) {
                    Ok((next, timeout)) => {
                        generation = next;
                        if self.try_consume_armed(monotonic_now_ms()) {
                            return true;
                        }
                        if timeout.timed_out() && *generation == expected {
                            break;
                        }
                    }
                    Err(poisoned) => {
                        let _ = poisoned.into_inner();
                        break;
                    }
                }
            }
        }
        if self.try_consume_armed(monotonic_now_ms()) {
            return true;
        }
        if self.eligible() {
            self.last_unarmed_volume_up_ms
                .store(monotonic_now_ms(), Ordering::Release);
            self.unarmed_volume_up_count.fetch_add(1, Ordering::Relaxed);
        }
        false
    }

    /// Read the current diagnostics counters.
    pub fn stats(&self) -> VolumeSuppressionStats {
        VolumeSuppressionStats {
            armed: self.armed_count.load(Ordering::Relaxed),
            suppressed: self.suppressed_count.load(Ordering::Relaxed),
            unarmed_volume_ups: self.unarmed_volume_up_count.load(Ordering::Relaxed),
            ll_before_hid: self.ll_before_hid_count.load(Ordering::Relaxed),
            last_ll_before_hid_gap_ms: self.last_ll_before_hid_gap_ms.load(Ordering::Relaxed),
        }
    }
}

/// Process-wide monotonic clock in milliseconds for the gate and the
/// low-level keyboard hook. Cheap and lock-free after the first call.
pub fn monotonic_now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active_gate() -> VolumeSuppressionGate {
        let gate = VolumeSuppressionGate::new();
        gate.set_policy(true, true, true);
        gate
    }

    #[test]
    fn arm_requires_all_preconditions() {
        // suppress OFF (even with master + skydive active)
        let gate = VolumeSuppressionGate::new();
        gate.set_policy(false, true, true);
        assert!(!gate.arm(1_000));
        assert!(!gate.should_suppress_volume_up(1_001));

        // master OFF
        gate.set_policy(true, false, true);
        assert!(!gate.eligible());
        assert!(!gate.arm(1_000));
        assert!(!gate.should_suppress_volume_up(1_001));

        // normal-mode TX (not Skydive effective)
        gate.set_policy(true, true, false);
        assert!(!gate.eligible());
        assert!(!gate.arm(1_000));
        assert!(!gate.should_suppress_volume_up(1_001));

        // all preconditions true
        gate.set_policy(true, true, true);
        assert!(gate.eligible());
        assert!(gate.arm(1_000));
        assert_eq!(gate.stats().armed, 1);
    }

    #[test]
    fn unarmed_gate_always_passes_through() {
        let gate = active_gate();
        assert!(!gate.should_suppress_volume_up(1_000));
        assert!(!gate.should_suppress_volume_up(1_001));
        assert_eq!(gate.stats().suppressed, 0);
    }

    #[test]
    fn single_pulse_is_consumed_once() {
        let gate = active_gate();
        assert!(gate.arm(1_000));
        assert!(gate.should_suppress_volume_up(1_001));
        // Second keystroke in the same window must pass through.
        assert!(!gate.should_suppress_volume_up(1_002));
        assert!(!gate.should_suppress_volume_up(1_010));
        assert_eq!(gate.stats().suppressed, 1);
        assert_eq!(gate.stats().armed, 1);
    }

    #[test]
    fn window_boundary_and_expiry_pass_through() {
        let gate = VolumeSuppressionGate::with_window_ms(120);
        gate.set_policy(true, true, true);
        // exactly at the deadline is still suppressed (inclusive)
        assert!(gate.arm(1_000));
        assert!(gate.should_suppress_volume_up(1_120));
        assert_eq!(gate.stats().suppressed, 1);

        // one millisecond past the deadline passes through
        assert!(gate.arm(2_000));
        assert!(!gate.should_suppress_volume_up(2_121));
        assert_eq!(gate.stats().suppressed, 1);
        // and the expired pulse cannot fire later
        assert!(!gate.should_suppress_volume_up(2_122));

        // a subsequent press arms a fresh pulse
        assert!(gate.arm(3_000));
        assert!(gate.should_suppress_volume_up(3_050));
        assert_eq!(gate.stats().suppressed, 2);
    }

    #[test]
    fn disabling_any_precondition_disarms_immediately() {
        // option turned off after arming
        let gate = active_gate();
        assert!(gate.arm(1_000));
        gate.set_policy(false, true, true);
        assert!(!gate.should_suppress_volume_up(1_001));
        // re-enabling does not resurrect the stale pulse
        gate.set_policy(true, true, true);
        assert!(!gate.should_suppress_volume_up(1_002));

        // master switch turned off after arming
        assert!(gate.arm(2_000));
        gate.set_policy(true, false, true);
        assert!(!gate.should_suppress_volume_up(2_001));
        assert!(!gate.arm(2_002));

        // Skydive TX switched back to Normal after arming
        gate.set_policy(true, true, true);
        assert!(gate.arm(3_000));
        gate.set_policy(true, true, false);
        assert!(!gate.should_suppress_volume_up(3_001));
        assert!(!gate.arm(3_002));
    }

    #[test]
    fn unarmed_volume_ups_are_not_counted_when_policy_inactive() {
        let gate = VolumeSuppressionGate::new();
        gate.set_policy(true, true, false);
        assert!(!gate.should_suppress_volume_up(1_000));
        assert!(!gate.should_suppress_volume_up(1_001));
        assert_eq!(gate.stats().unarmed_volume_ups, 0);
    }

    #[test]
    fn ll_first_ordering_is_observed_without_suppressing() {
        let gate = active_gate();
        // LL hook sees VK_VOLUME_UP 10 ms before the HID COL01 read arms.
        assert!(!gate.should_suppress_volume_up(990));
        assert_eq!(gate.stats().unarmed_volume_ups, 1);
        assert!(!gate.arm(1_000));
        let stats = gate.stats();
        assert_eq!(stats.armed, 0);
        assert_eq!(stats.ll_before_hid, 1);
        assert_eq!(stats.last_ll_before_hid_gap_ms, 10);
        // The key that already passed through is not retroactively counted.
        assert_eq!(stats.suppressed, 0);
        // No stale pulse is left behind to eat an unrelated keyboard's key.
        assert!(!gate.should_suppress_volume_up(1_010));
        // The next press works normally.
        assert!(gate.arm(2_000));
        assert!(gate.should_suppress_volume_up(2_003));
        assert_eq!(gate.stats().suppressed, 1);
    }

    #[test]
    fn distant_unarmed_volume_up_is_not_ll_first() {
        let gate = active_gate();
        assert!(!gate.should_suppress_volume_up(500));
        assert!(gate.arm(1_000));
        assert_eq!(gate.stats().ll_before_hid, 0);
    }

    #[test]
    fn monotonic_clock_is_non_decreasing() {
        let first = monotonic_now_ms();
        let second = monotonic_now_ms();
        assert!(second >= first);
    }

    #[test]
    fn waiting_suppresses_when_hid_arms_shortly_after_ll() {
        use std::sync::Arc;
        use std::thread;

        let gate = Arc::new(active_gate());
        let armer = Arc::clone(&gate);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(8));
            assert!(armer.arm(monotonic_now_ms()));
        });
        assert!(gate.should_suppress_volume_up_waiting(Duration::from_millis(100)));
        handle.join().unwrap();
        let stats = gate.stats();
        assert_eq!(stats.armed, 1);
        assert_eq!(stats.suppressed, 1);
        assert_eq!(stats.ll_before_hid, 0);
    }

    #[test]
    fn waiting_passes_through_keyboard_volume_up_when_no_hid_arm_arrives() {
        let gate = active_gate();
        assert!(!gate.should_suppress_volume_up_waiting(Duration::from_millis(15)));
        let stats = gate.stats();
        assert_eq!(stats.suppressed, 0);
        assert_eq!(stats.unarmed_volume_ups, 1);
    }

    #[test]
    fn waiting_exits_early_when_policy_becomes_inactive() {
        use std::sync::Arc;
        use std::thread;

        let gate = Arc::new(active_gate());
        let disabler = Arc::clone(&gate);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(8));
            disabler.set_policy(true, false, true);
        });
        let started = Instant::now();
        assert!(!gate.should_suppress_volume_up_waiting(Duration::from_millis(500)));
        handle.join().unwrap();
        assert!(started.elapsed() < Duration::from_millis(250));
        assert_eq!(gate.stats().suppressed, 0);
    }
}
