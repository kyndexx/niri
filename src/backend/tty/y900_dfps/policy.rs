//! Clock input is CLOCK_MONOTONIC, independent of animation speed and wall time.

use std::io;
use std::time::Duration;

pub(super) fn kernel_healthy(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "N")
}

pub(super) fn handoff<T: Copy + Eq>(enable: bool, manual: T, live: Option<T>, pair: (T, T)) -> T {
    let paired = |m| m == pair.0 || m == pair.1;
    live.filter(|&m| paired(m) && (enable || paired(manual)))
        .unwrap_or(manual)
}

const HOLD: Duration = Duration::from_secs(3);
const MOTION_GAP: Duration = Duration::from_millis(100);
const MIN_PIXELS: u64 = 3840 * 2560 / 40;

/// A bounded wait for a single real presentation. Unrelated pointer or
/// client events must not keep pushing a stranded request into the future.
#[derive(Default)]
pub(super) struct Boundary {
    end: Option<Duration>,
    busy: bool,
}

impl Boundary {
    pub(super) fn wait(&mut self, now: Duration) -> (bool, Option<Duration>) {
        let first = self.end.is_none();
        let end = *self.end.get_or_insert(now + Duration::from_millis(750));
        (first, (now < end).then_some(end))
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn queue_busy(&mut self) {
        self.busy = true;
    }

    pub(super) fn presented(&mut self) {
        // Permit another attempt, without extending the original timeout.
        self.busy = false;
    }

    pub(super) fn blocked(&self, now: Duration) -> bool {
        self.busy || self.end.is_some_and(|end| now >= end)
    }
}

#[derive(Default)]
pub(super) struct Activity {
    until: Option<Duration>,
    last_change: Option<Duration>,
}

impl Activity {
    pub(super) fn rebase(&mut self) {
        self.last_change = None;
    }

    pub(super) fn interact(&mut self, now: Duration) {
        self.until = Some(now + HOLD);
    }

    // Only the threshold matters. Stop reading damage once it is met,
    // including when the scene contains more than one large surface.
    pub(super) fn damage_regions(&mut self, now: Duration, areas: impl Iterator<Item = u64>) {
        let mut remaining = MIN_PIXELS;
        for area in areas {
            if area >= remaining {
                self.damage(now, MIN_PIXELS);
                return;
            }
            remaining -= area;
        }
    }

    // Two substantial changes in a short interval. A lone redraw (clock tick,
    // buffer invalidation, etc.) must not keep an idle desktop fast.
    pub(super) fn damage(&mut self, now: Duration, pixels: u64) {
        if pixels < MIN_PIXELS {
            return;
        }
        if self
            .last_change
            .replace(now)
            .is_some_and(|prev| now.saturating_sub(prev) <= MOTION_GAP)
        {
            self.interact(now);
        }
    }

    pub(super) fn fast_until(&self, now: Duration) -> Option<Duration> {
        self.until.filter(|&end| now < end)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Switch {
    pub(super) enabled: bool,
    pub(super) fault: bool,
    // An ioctl can report success after the DRM state swap even if hardware
    // programming failed. An explicit Off must not erase this distinction.
    pub(super) untrusted: bool,
}

impl Switch {
    // Do not defer a visible modeset until unlock or hot-unplug. Once
    // blocked, entering from another rate requires an explicit Off/On.
    pub(super) fn guard_entry(&mut self, enable: bool, paired: bool, allowed: bool) {
        if enable && !self.enabled && !paired && !allowed {
            self.fault = true;
        }
    }

    pub(super) fn check_health(&mut self, healthy: bool) {
        if !healthy {
            self.untrusted = true;
            self.fault = true;
        }
    }

    // Return the ioctl result separately from the hardware latch. In
    // particular, Ok + fault means KMS state moved but scanout is unknown.
    pub(super) fn transition(
        &mut self,
        mut read_count: impl FnMut() -> Option<u64>,
        commit: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.enabled || self.fault {
            return Err(io::Error::other("DFPS inactive"));
        }
        let before = read_count();
        self.check_health(before.is_some());
        if self.fault {
            return Err(io::Error::other("DFPS kernel fault before commit"));
        }
        let result = commit();
        // A successful ioctl must have reached *one* verified DPU + DSI
        // completion. A rejected/busy submission must not advance it.
        let after = read_count();
        self.check_health(
            before
                .zip(after)
                .is_some_and(|(a, b)| a.checked_add(u64::from(result.is_ok())) == Some(b)),
        );
        if result
            .as_ref()
            .is_err_and(|e| e.kind() != io::ErrorKind::WouldBlock)
        {
            self.fault = true;
        }
        result
    }

    // Only a rising edge is allowed to enter the timing pair through a normal
    // modeset. Re-reading configuration must never undo a transient switch.
    pub(super) fn configure<T: Copy + Eq>(
        &mut self,
        enable: bool,
        manual: T,
        current: T,
        slow: T,
        fast: T,
    ) -> T {
        let was_enabled = self.enabled;
        self.enabled = enable;
        if !enable {
            self.fault = self.untrusted;
            manual
        } else if !self.fault && !was_enabled && current != slow && current != fast {
            fast
        } else {
            current
        }
    }
}

/// Public settings remain at their last accepted values while a restoration
/// is queued. A failed configuration is not a new request on every reload.
#[derive(Clone, Copy)]
pub(super) struct Control<T> {
    pub(super) manual: T,
    pub(super) switch: Switch,
    pub(super) restore: Option<T>,
    rejected: Option<(bool, T)>,
}

impl<T: Copy + Eq> Control<T> {
    pub(super) fn new(manual: T) -> Self {
        Self {
            manual,
            switch: Switch::default(),
            restore: None,
            rejected: None,
        }
    }

    // A rebuilt surface cannot distinguish the old request from a config
    // reload. Keep the accepted settings until the user changes the request.
    pub(super) fn reattach(mut self, enable: bool, requested: T) -> Self {
        self.restore = None;
        self.rejected = Some((enable, requested));
        self.switch.fault = true;
        self
    }

    pub(super) fn pending(&self, staged: bool, presented: bool) -> bool {
        staged || self.restore.is_some() || (!presented && !self.switch.fault)
    }

    pub(super) fn needs_boundary(&self) -> bool {
        self.restore.is_some() || (self.switch.enabled && !self.switch.fault)
    }

    // After a pause the first real presentation must precede any switch.
    // Keep a faulted automatic session on the inherited timing as well:
    // the latch still prevents a transition or a replay of rejected input.
    pub(super) fn inherit_on_resume(&self, pair: (T, T)) -> bool {
        self.restore.is_none()
            && (self.switch.enabled
                || (!self.switch.fault && (self.manual == pair.0 || self.manual == pair.1)))
    }

    pub(super) fn frame_failed(&mut self, presented: bool) -> bool {
        if self.switch.fault || (presented && !self.needs_boundary()) {
            return false;
        }
        self.fail();
        true
    }

    /// Plan without publishing the new selection. A differing returned mode
    /// must be accepted by use_mode before the caller installs this plan.
    pub(super) fn plan(
        mut self,
        enable: bool,
        manual: T,
        current: T,
        pair: (T, T),
        allow_entry: bool,
        healthy: impl FnOnce() -> bool,
    ) -> (Self, T) {
        if self.rejected == Some((enable, manual)) {
            return (self, current);
        }
        self.rejected = None;
        self.restore = None;
        let (slow, fast) = pair;
        let paired = current == slow || current == fast;
        // Don't enqueue a restoration which may run on some future unlock
        // or hot-unplug. Preserve the last acknowledged IPC settings.
        if !enable && manual != current && !allow_entry {
            self.rejected = Some((false, manual));
            self.switch.fault = true;
            return (self, current);
        }
        if !enable
            && !self.switch.fault
            && paired
            && manual != current
            && (manual == slow || manual == fast)
        {
            self.restore = Some(manual);
            return (self, current);
        }
        self.switch.guard_entry(enable, paired, allow_entry);
        if enable && !self.switch.fault {
            self.switch.check_health(healthy());
        }
        self.manual = manual;
        let mode = self.switch.configure(enable, manual, current, slow, fast);
        (self, mode)
    }

    pub(super) fn reject(&mut self, plan: Self) {
        self.rejected = Some((plan.switch.enabled, plan.manual));
        self.restore = None;
        self.switch.fault = true;
    }

    pub(super) fn fail(&mut self) {
        if let Some(rate) = self.restore.take() {
            self.rejected = Some((false, rate));
        }
        self.switch.fault = true;
    }

    pub(super) fn cancel_restore(&mut self) -> bool {
        if self.restore.is_none() {
            return false;
        }
        self.fail();
        true
    }

    pub(super) fn finish_restore(&mut self) {
        if let Some(rate) = self.restore.take() {
            self.switch.enabled = false;
            self.manual = rate;
        }
    }

    pub(super) fn transition(
        &mut self,
        read_count: impl FnMut() -> Option<u64>,
        commit: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut trial = self.switch;
        // A fixed-to-fixed paired request may also use this queue.
        trial.enabled |= self.restore.is_some();
        let result = trial.transition(read_count, commit);
        self.switch.untrusted = trial.untrusted;
        if trial.fault {
            self.fail();
        } else if result.is_ok() {
            self.finish_restore();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(t: u64) -> Duration {
        Duration::from_millis(t)
    }

    #[test]
    fn motion_stops_at_the_threshold_and_counts_only_one_change_per_frame() {
        let mut activity = Activity::default();
        activity.damage_regions(ms(0), [0, MIN_PIXELS - 1].into_iter());
        let mut areas = [MIN_PIXELS - 1, 1, u64::MAX].into_iter();
        activity.damage_regions(ms(10), areas.by_ref());
        assert_eq!(areas.next(), Some(u64::MAX));
        assert!(activity.fast_until(ms(10)).is_none());
        activity.damage_regions(ms(110), [u64::MAX, MIN_PIXELS].into_iter());
        assert_eq!(activity.fast_until(ms(110)), Some(ms(3110)));
        activity.damage_regions(ms(120), std::iter::empty());
        assert!(activity.fast_until(ms(3110)).is_none());
    }

    fn counts(after: Option<u64>) -> impl FnMut() -> Option<u64> {
        let mut reads = [Some(17), after].into_iter();
        move || reads.next().unwrap()
    }

    #[test]
    fn accepted_ioctl_needs_exactly_one_healthy_driver_completion() {
        for after in [None, Some(0), Some(17), Some(18), Some(19)] {
            let mut switch = Switch::default();
            switch.configure(true, 90, 60, 60, 120);
            assert!(switch.transition(counts(after), || Ok(())).is_ok());
            assert_eq!(switch.fault, after != Some(18));
            assert_eq!(switch.untrusted, switch.fault);
        }
        let mut switch = Switch::default();
        switch.configure(true, 90, 60, 60, 120);
        assert!(switch
            .transition(counts(Some(18)), || Err(io::ErrorKind::WouldBlock.into()))
            .is_err());
        assert!(switch.untrusted && switch.fault);
    }

    #[test]
    fn handoff_keeps_live_timing_and_independent_manual_selection() {
        let pair = (60, 120);
        for live in [60, 120] {
            for saved in [30, 60, 90, 120, 144] {
                let current = handoff(true, saved, Some(live), pair);
                let (plan, mode) =
                    Control::new(saved).plan(true, saved, current, pair, true, || true);
                assert_eq!((mode, plan.manual), (live, saved));
                assert!(plan.switch.enabled && plan.restore.is_none());
                let fixed = handoff(false, saved, Some(live), pair);
                let (plan, mode) =
                    Control::new(saved).plan(false, saved, fixed, pair, true, || true);
                if saved == 60 || saved == 120 {
                    assert_eq!(mode, live);
                    assert_eq!(plan.restore, (live != saved).then_some(saved));
                } else {
                    assert_eq!(mode, saved);
                    assert_eq!(plan.restore, None);
                }
                assert_eq!(handoff(true, saved, None, pair), saved);
                assert_eq!(handoff(true, saved, Some(90), pair), saved);
            }
        }
    }

    #[test]
    fn vt_resume_preserves_manual_and_latched_state() {
        let pair = (60, 120);
        for manual in [30, 60, 90, 120, 144] {
            let mut c = Control::new(manual);
            assert_eq!(c.inherit_on_resume(pair), matches!(manual, 60 | 120));
            c.switch.enabled = true;
            assert!(c.inherit_on_resume(pair));
            let (mut resumed, selected) = c.plan(true, manual, 60, pair, true, || true);
            assert_eq!((selected, resumed.manual), (60, manual));
            resumed.fail();
            assert!(resumed.inherit_on_resume(pair));
            let (stopped, selected) = resumed.plan(true, manual, 120, pair, true, || panic!());
            assert_eq!((selected, stopped.manual), (120, manual));
            assert!(stopped.switch.fault && !stopped.needs_boundary());
        }
        let (off, mode) = Control::new(120).plan(false, 120, 60, pair, true, || true);
        assert_eq!((mode, off.restore), (60, Some(120)));
        assert!(!off.inherit_on_resume(pair));
    }

    #[test]
    fn healthy_disable_waits_for_a_seamless_boundary_in_both_directions() {
        for (current, manual) in [(60, 120), (120, 60)] {
            let mut c = Control::new(manual);
            c.switch.enabled = true;
            let (mut next, selected) = c.plan(false, manual, current, (60, 120), true, || true);
            assert_eq!(selected, current);
            assert_eq!(next.restore, Some(manual));
            assert!(next.switch.enabled);
            let busy = next.transition(|| Some(17), || Err(io::ErrorKind::WouldBlock.into()));
            assert!(busy.is_err() && !next.switch.fault);
            assert_eq!(next.restore, Some(manual));
            // A reload while the flip is pending must not stage a normal modeset.
            let (mut next, selected) = next.plan(false, manual, current, (60, 120), true, || true);
            assert_eq!(selected, current);
            next.transition(counts(Some(18)), || Ok(())).unwrap();
            assert!(next.restore.is_none() && !next.switch.enabled && !next.switch.fault);
            assert_eq!(next.manual, manual);
        }
    }

    #[test]
    fn paired_manual_changes_publish_only_after_success() {
        let c = Control::new(60);
        let (mut next, selected) = c.plan(false, 120, 60, (60, 120), true, || true);
        assert_eq!((selected, next.manual), (60, 60));
        next.transition(counts(Some(18)), || Ok(())).unwrap();
        assert_eq!(next.manual, 120);
        assert!(!next.switch.enabled);
    }

    #[test]
    fn rejected_restore_keeps_last_selection_and_never_falls_back() {
        let mut c = Control::new(90);
        c.switch.enabled = true;
        let (mut next, _) = c.plan(false, 120, 60, (60, 120), true, || true);
        assert!(next
            .transition(|| Some(17), || Err(io::ErrorKind::InvalidInput.into()))
            .is_err());
        assert!(next.switch.enabled && next.switch.fault && next.restore.is_none());
        assert_eq!(next.manual, 90);
        let (next, selected) = next.plan(false, 120, 60, (60, 120), true, || true);
        assert_eq!(selected, 60);
        assert!(next.switch.fault && next.restore.is_none());
        let (recovery, selected) = next.plan(false, 90, 60, (60, 120), true, || true);
        assert_eq!(selected, 90);
        assert!(!recovery.switch.enabled && !recovery.switch.fault);
    }

    #[test]
    fn failed_normal_modeset_restores_previous_settings_and_latches_even_when_off() {
        for (was_enabled, enable, current, manual) in [
            (true, false, 60, 144),
            (false, false, 90, 30),
            (false, true, 90, 144),
        ] {
            let mut c = Control::new(90);
            c.switch.enabled = was_enabled;
            let (plan, selected) = c.plan(enable, manual, current, (60, 120), true, || true);
            assert_ne!(selected, current);
            c.reject(plan);
            assert_eq!((c.manual, c.switch.enabled), (90, was_enabled));
            assert!(c.switch.fault);
            let (repeat, mode) = c.plan(enable, manual, current, (60, 120), true, || true);
            assert_eq!(mode, current);
            assert_eq!(repeat.manual, 90);
            assert!(repeat.switch.fault && repeat.restore.is_none());
        }
    }

    #[test]
    fn late_fault_during_restoration_does_not_publish_success() {
        let mut c = Control::new(90);
        c.switch.enabled = true;
        let (mut next, _) = c.plan(false, 60, 120, (60, 120), true, || true);
        assert!(next.transition(counts(None), || Ok(())).is_ok());
        assert_eq!(next.manual, 90);
        assert!(next.switch.enabled && next.switch.untrusted && next.switch.fault);
        // DRM moved to 60, but this reload cannot acknowledge hardware recovery.
        let (next, mode) = next.plan(false, 60, 60, (60, 120), true, || true);
        assert_eq!(mode, 60);
        assert!(next.switch.fault && next.restore.is_none());
    }

    #[test]
    fn new_request_cancels_a_queued_restore() {
        let mut c = Control::new(60);
        c.switch.enabled = true;
        let (waiting, mode) = c.plan(false, 60, 120, (60, 120), true, || true);
        assert_eq!(mode, 120);
        assert_eq!(waiting.restore, Some(60));
        let (again, mode) = waiting.plan(true, 60, 120, (60, 120), true, || true);
        assert_eq!(mode, 120);
        assert!(again.switch.enabled && again.restore.is_none());
    }

    #[test]
    fn blocked_and_interrupted_restores_never_replay_on_resume() {
        for enabled in [true, false] {
            for manual in [60, 90, 120, 144] {
                let current = if manual == 120 { 60 } else { 120 };
                let mut c = Control::new(30);
                c.switch.enabled = enabled;
                let (blocked, mode) = c.plan(false, manual, current, (60, 120), false, || true);
                assert_eq!(mode, current);
                assert!(blocked.switch.fault && blocked.restore.is_none());
                let (again, mode) = blocked.plan(false, manual, current, (60, 120), true, || true);
                assert_eq!(
                    (mode, again.switch.enabled, again.manual),
                    (current, enabled, 30)
                );
                assert!(again.restore.is_none() && again.switch.fault);
                if manual == 60 || manual == 120 {
                    let (mut waiting, _) = c.plan(false, manual, current, (60, 120), true, || true);
                    assert!(waiting.cancel_restore());
                    assert!(!waiting.cancel_restore());
                    let (again, mode) =
                        waiting.plan(false, manual, current, (60, 120), true, || true);
                    assert_eq!(
                        (mode, again.switch.enabled, again.manual),
                        (current, enabled, 30)
                    );
                    assert!(again.restore.is_none() && again.switch.fault);
                }
            }
        }
    }

    #[test]
    fn failed_frame_stops_redraw_requests_without_leaving_pending() {
        for presented in [false, true] {
            let mut auto = Control::new(90);
            auto.switch.enabled = true;
            assert!(auto.needs_boundary());
            assert_eq!(auto.pending(false, presented), !presented);
            assert!(auto.frame_failed(presented));
            assert!(!auto.needs_boundary() && !auto.pending(false, presented));
            assert!(!auto.frame_failed(presented));
            let (again, selected) = auto.plan(true, 90, 60, (60, 120), true, || true);
            assert_eq!(selected, 60);
            assert!(again.switch.fault && !again.needs_boundary());
        }
        let mut fixed = Control::new(60);
        assert!(!fixed.frame_failed(true));
        assert!(!fixed.switch.fault);
        assert!(fixed.frame_failed(false));
        assert!(!fixed.pending(false, false));
        assert!(fixed.pending(true, false));
    }

    #[test]
    fn unexpected_busy_waits_for_presentation_and_keeps_original_limit() {
        let mut b = Boundary::default();
        b.queue_busy();
        assert_eq!(b.wait(ms(10)), (true, Some(ms(760))));
        assert!(b.blocked(ms(11)));
        assert_eq!(b.wait(ms(11)), (false, Some(ms(760))));
        b.presented();
        assert!(!b.blocked(ms(500)));
        b.queue_busy();
        assert_eq!(b.wait(ms(500)), (false, Some(ms(760))));
        b.presented();
        assert!(b.blocked(ms(760)));
        assert_eq!(b.wait(ms(760)), (false, None));
        b.clear();
        assert!(!b.blocked(ms(761)));
    }

    #[test]
    fn reattach_preserves_last_accepted_settings_and_latches_failure() {
        for enabled in [false, true] {
            let mut old = Control::new(90);
            old.switch.enabled = enabled;
            old.switch.untrusted = enabled;
            old.fail();
            for requested in [(true, 144), (false, 30), (enabled, 90)] {
                let (enable, manual) = requested;
                let saved = old.reattach(enable, manual);
                let (again, mode) = saved.plan(enable, manual, 60, (60, 120), true, || panic!());
                assert_eq!(
                    (mode, again.manual, again.switch.enabled),
                    (60, 90, enabled)
                );
                assert_eq!(again.switch.untrusted, enabled);
                assert!(again.switch.fault && !again.needs_boundary());
                assert!(!again.pending(false, false));
                let (off, mode) = again.plan(false, 120, 60, (60, 120), true, || true);
                assert_eq!(mode, 120);
                assert_eq!(off.switch.fault, enabled);
            }
        }
    }

    #[test]
    fn rebasing_forgets_damage_but_preserves_hold() {
        let mut activity = Activity::default();
        activity.interact(ms(0));
        activity.damage(ms(100), MIN_PIXELS);
        activity.rebase();
        activity.damage(ms(120), MIN_PIXELS);
        assert_eq!(activity.fast_until(ms(120)), Some(ms(3000)));
        activity.damage(ms(140), MIN_PIXELS);
        assert_eq!(activity.fast_until(ms(140)), Some(ms(3140)));
    }

    #[test]
    fn blocked_frame_requests_one_redraw_and_times_out_without_polling() {
        let mut b = Boundary::default();
        assert_eq!(b.wait(ms(200)), (true, Some(ms(950))));
        for i in 201..950 {
            assert_eq!(b.wait(ms(i)), (false, Some(ms(950))));
        }
        assert_eq!(b.wait(ms(950)), (false, None));
        b.clear();
        assert_eq!(b.wait(ms(1200)), (true, Some(ms(1950))));
    }

    #[test]
    fn blocked_entry_never_modesets_automatically_on_resume() {
        let mut s = Switch::default();
        s.guard_entry(true, false, false);
        assert_eq!(s.configure(true, 90, 90, 60, 120), 90);
        s.guard_entry(true, false, true);
        assert_eq!(s.configure(true, 90, 90, 60, 120), 90);
        assert!(s.fault);
        assert_eq!(s.configure(false, 90, 90, 60, 120), 90);
        s.guard_entry(true, false, true);
        assert_eq!(s.configure(true, 90, 90, 60, 120), 120);
        s.guard_entry(true, true, false);
        assert_eq!(s.configure(true, 90, 60, 60, 120), 60);
        assert!(!s.fault);
    }

    #[test]
    fn require_explicit_healthy_kernel_before_commit() {
        assert!(kernel_healthy(Some("N\n")));
        for value in [None, Some("Y"), Some(""), Some("n"), Some("N\nY")] {
            let mut s = Switch::default();
            s.configure(true, 120, 120, 60, 120);
            assert!(s
                .transition(|| kernel_healthy(value).then_some(0), || panic!("commit"))
                .is_err());
            assert!(s.fault && s.untrusted);
        }
    }

    #[test]
    fn late_failure_preserves_ioctl_result_and_blocks_even_same_mode_recovery() {
        let mut s = Switch::default();
        s.configure(true, 60, 120, 60, 120);
        assert!(s.transition(counts(None), || Ok(())).is_ok());
        assert!(s.fault && s.untrusted);
        assert_eq!(s.configure(false, 60, 60, 60, 120), 60);
        assert!(!s.enabled && s.fault);
        assert_eq!(s.configure(false, 90, 60, 60, 120), 90);
        assert_eq!(s.configure(true, 90, 90, 60, 120), 90);
        assert!(s.transition(|| Some(17), || panic!("retry")).is_err());
    }

    #[test]
    fn only_a_healthy_busy_queue_can_retry() {
        let mut s = Switch::default();
        s.configure(true, 120, 120, 60, 120);
        let busy = || Err(io::ErrorKind::WouldBlock.into());
        assert!(s.transition(|| Some(17), busy).is_err());
        assert!(!s.fault);
        assert!(s.transition(counts(Some(18)), || Ok(())).is_ok());
        assert!(s.transition(counts(None), busy).is_err());
        assert!(s.fault);
    }

    #[test]
    fn rejected_commit_stays_latched_until_explicit_off() {
        let mut s = Switch::default();
        s.configure(true, 90, 120, 60, 120);
        assert!(s
            .transition(|| Some(17), || Err(io::ErrorKind::InvalidInput.into()))
            .is_err());
        assert_eq!(s.configure(true, 90, 120, 60, 120), 120);
        assert!(s.fault && !s.untrusted);
        assert_eq!(s.configure(false, 90, 120, 60, 120), 90);
        assert!(!s.fault);
    }

    #[test]
    fn touch_boosts_immediately_and_renews_from_last_motion() {
        let mut activity = Activity::default();
        activity.interact(ms(5));
        assert_eq!(activity.fast_until(ms(5)), Some(ms(3005)));
        activity.interact(ms(2900));
        assert_eq!(activity.fast_until(ms(5899)), Some(ms(5900)));
        assert_eq!(activity.fast_until(ms(5900)), None);
    }

    #[test]
    fn ignore_tiny_animations_and_isolated_full_repaints() {
        let mut activity = Activity::default();
        for t in (0..5000).step_by(10) {
            activity.damage(
                ms(t),
                if t % 1000 == 0 {
                    3840 * 2560
                } else {
                    MIN_PIXELS - 1
                },
            );
            assert!(activity.fast_until(ms(t)).is_none());
        }
    }

    #[test]
    fn sustained_video_renews_but_one_more_frame_after_a_pause_does_not() {
        let mut activity = Activity::default();
        for t in (0..=4000).step_by(40) {
            activity.damage(ms(t), MIN_PIXELS);
        }
        assert_eq!(activity.fast_until(ms(4000)), Some(ms(7000)));
        activity.damage(ms(4500), MIN_PIXELS);
        assert!(activity.fast_until(ms(7000)).is_none());
    }

    #[test]
    fn explicit_manual_change_is_deferred_until_disable() {
        let mut switch = Switch::default();
        assert_eq!(switch.configure(true, 90, 90, 60, 120), 120);
        assert_eq!(switch.configure(true, 144, 60, 60, 120), 60);
        assert_eq!(switch.configure(false, 144, 60, 60, 120), 144);
    }

    #[test]
    fn failed_entry_does_not_retry_on_reload() {
        let mut switch = Switch::default();
        assert_eq!(switch.configure(true, 30, 30, 60, 120), 120);
        switch.fault = true;
        assert_eq!(switch.configure(true, 30, 30, 60, 120), 30);
        assert!(switch.fault);
        assert_eq!(switch.configure(false, 30, 30, 60, 120), 30);
        assert_eq!(switch.configure(true, 30, 30, 60, 120), 120);
    }

    #[test]
    fn all_manual_rates_survive_reload_and_failure() {
        for manual in [30, 60, 90, 120, 144] {
            let mut switch = Switch::default();
            assert_eq!(
                switch.configure(true, manual, manual, 60, 120),
                if manual == 60 { 60 } else { 120 }
            );
            assert_eq!(switch.configure(true, manual, 60, 60, 120), 60);
            switch.fault = true;
            assert_eq!(switch.configure(true, manual, 60, 60, 120), 60);
            assert!(switch.fault);
            assert_eq!(switch.configure(false, manual, 60, 60, 120), manual);
            assert!(!switch.fault);
        }
    }
}
