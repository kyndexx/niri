//! Experimental, strictly discrete refresh control for one bonded Y900 panel.
mod policy;
#[cfg(test)]
mod scene_tests;

use smithay::backend::drm::compositor::Y900PendingMode;
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::LibinputInputBackend;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Kind};

use self::policy::{Activity, Boundary, Control};
use super::*;

fn kernel_count() -> Option<u64> {
    let count = std::fs::read_to_string("/sys/module/msm/parameters/y900_dfps_switches")
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let fault = std::fs::read_to_string("/sys/module/msm/parameters/y900_dfps_fault");
    policy::kernel_healthy(fault.ok().as_deref()).then_some(count)
}

fn kernel_healthy() -> bool {
    kernel_count().is_some()
}

pub(super) struct Failure(Control<DrmMode>, DrmMode);

#[derive(Default)]
pub(super) struct Driver {
    wake: Option<(Duration, RegistrationToken)>,
    // Only DSI-1 creates a Panel. Keep no DRM handles or frame state.
    failed: Option<(DrmNode, Control<DrmMode>, DrmMode)>,
}

impl Driver {
    pub(super) fn detach(&mut self, node: DrmNode, surface: &mut Surface) {
        let Some(panel) = &mut surface.dfps else {
            return;
        };
        panel.interrupt(&mut surface.compositor);
        self.failed = panel
            .control
            .switch
            .fault
            .then(|| (node, panel.control, surface.compositor.current_mode()));
    }

    pub(super) fn failure(&self, node: DrmNode, connector: &connector::Info) -> Option<Failure> {
        let (saved_node, mut control, current) = self.failed?;
        if node != saved_node {
            return None;
        }
        // Never revive a failed automatic switch just because the driver
        // stopped advertising the old manual rate. Panel::new requires 120.
        let mode = [current, control.manual]
            .into_iter()
            .find(|m| connector.modes().contains(m))
            .or_else(|| {
                connector
                    .modes()
                    .iter()
                    .copied()
                    .find(|m| m.size() == (3840, 2560) && m.vrefresh() == 120)
            })?;
        if !connector.modes().contains(&control.manual) {
            control.manual = mode;
        }
        Some(Failure(control, mode))
    }

    pub(super) fn start() -> Option<Self> {
        let matches = |path: &str, value: &str| {
            std::fs::read_to_string(path).is_ok_and(|s| s.trim() == value)
        };
        (std::env::var_os("NIRI_Y900_DFPS").is_some_and(|v| v == "1")
            && matches("/etc/tb522fu/board", "lenovo-tb522fu")
            && matches("/sys/module/msm/parameters/y900_dfps", "Y")
            && kernel_healthy()
            && std::fs::read("/sys/firmware/devicetree/base/compatible")
                .is_ok_and(|dt| needs_dsi_handoff(&dt, "DSI-1")))
        .then(Self::default)
    }

    fn schedule(&mut self, niri: &Niri, deadline: Option<Duration>) -> bool {
        // Reuse an earlier wake while activity extends the hold. A blocked
        // commit, however, can bring the required wake closer.
        if matches!((&self.wake, deadline), (Some((old, _)), Some(new)) if *old <= new) {
            return true;
        }
        if let Some((_, token)) = self.wake.take() {
            niri.event_loop.remove(token);
        }
        if let Some(end) = deadline {
            let timer = Timer::from_duration(end.saturating_sub(get_monotonic_time()));
            let result = niri.event_loop.insert_source(timer, |_, _, state| {
                if let Some(driver) = &mut state.backend.tty().dfps {
                    driver.wake = None;
                }
                TimeoutAction::Drop
            });
            let Ok(token) = result else { return false };
            self.wake = Some((end, token));
        }
        true
    }
}

// An inherited display can be scanning either member of the pair. Do not
// force the saved manual mode during compositor handoff before the first
// opportunity for a non-modesetting swap.
pub(super) fn inherited_mode(
    drm: &DrmDevice,
    conn: connector::Handle,
    crtc: crtc::Handle,
) -> Option<DrmMode> {
    let info = drm.get_connector(conn, false).ok()?;
    let encoder = drm.get_encoder(info.current_encoder()?).ok()?;
    if encoder.crtc() != Some(crtc) || find_drm_property(drm, crtc, "ACTIVE")?.2 != 1 {
        return None;
    }
    // The outgoing Y900 session removes its buffers but leaves timing on.
    // Require a live primary only at the actual switch after presentation.
    drm.get_crtc(crtc).ok()?.mode()
}

pub(super) struct Panel {
    slow: DrmMode,
    fast: DrmMode,
    control: Control<DrmMode>,
    staged: Option<(Control<DrmMode>, Y900PendingMode)>,
    boundary: Boundary,
    paused: bool,
    changed: bool,
    presented: bool,
    activity: Activity,
    tracker: Option<OutputDamageTracker>,
}

impl Panel {
    pub(super) fn new(connector: &connector::Info, manual: DrmMode) -> Option<Self> {
        let timing = |vertical, rate, kind: ModeTypeFlags| {
            connector.modes().iter().copied().find(|mode| {
                let raw = drm_mode_modeinfo::from(*mode);
                mode.size() == (3840, 2560)
                    && mode.clock() == 1_434_576
                    && mode.hsync() == (4000, 4052, 4180)
                    && mode.vsync() == vertical
                    && mode.hskew() == 0
                    && mode.vrefresh() == rate
                    && mode.vscan() == 0
                    && raw.flags == 0
                    && raw.type_ == kind.bits()
            })
        };
        Some(Self {
            slow: timing((5446, 5448, 5720), 60, ModeTypeFlags::DRIVER)?,
            fast: timing(
                (2586, 2588, 2860),
                120,
                ModeTypeFlags::DRIVER | ModeTypeFlags::PREFERRED,
            )?,
            control: Control::new(manual),
            staged: None,
            boundary: Boundary::default(),
            paused: false,
            changed: false,
            presented: false,
            activity: Activity::default(),
            tracker: None,
        })
    }

    pub(super) fn initial(
        &mut self,
        enable: bool,
        live: Option<DrmMode>,
        allowed: bool,
        failure: Option<Failure>,
    ) -> DrmMode {
        let manual = self.control.manual;
        if let Some(Failure(saved, current)) = failure {
            self.control = saved.reattach(enable, manual);
            return live
                .filter(|&m| m == self.slow || m == self.fast)
                .unwrap_or(current);
        }
        let current = policy::handoff(enable, manual, live, (self.slow, self.fast));
        let (plan, mode) = self.control.plan(
            enable,
            manual,
            current,
            (self.slow, self.fast),
            allowed,
            kernel_healthy,
        );
        self.install(plan);
        mode
    }

    pub(super) fn inherit_on_resume(&self) -> bool {
        self.staged.is_none() && self.control.inherit_on_resume((self.slow, self.fast))
    }

    pub(super) fn configure(
        &mut self,
        compositor: &mut GbmDrmCompositor,
        enable: bool,
        manual: DrmMode,
        allow_entry: bool,
    ) {
        self.acknowledge(compositor);
        if let Some((old, _)) = &self.staged {
            if allow_entry && old.manual == manual && old.switch.enabled == enable {
                return;
            }
            // A superseding request is not an automatic retry.
            self.cancel(compositor, !allow_entry);
        }
        let current = compositor.pending_mode();
        let (plan, selected) = self.control.plan(
            enable,
            manual,
            current,
            (self.slow, self.fast),
            allow_entry,
            kernel_healthy,
        );
        if selected == current {
            self.install(plan);
            return;
        }
        // Only explicit transitions involving other rates or manual
        // recovery come here. Ordinary 60/120 requests use transition().
        match compositor.y900_stage_manual_mode(selected) {
            Ok(ticket) => {
                self.staged = Some((plan, ticket));
                self.boundary.clear();
                self.reset_activity();
            }
            Err(err) => {
                warn!("Y900 manual mode preflight failed: {err}");
                self.control.reject(plan);
                self.reset_activity();
            }
        }
    }

    fn acknowledge(&mut self, compositor: &GbmDrmCompositor) {
        let Some((_, ticket)) = &self.staged else {
            return;
        };
        if compositor.y900_manual_mode_committed(ticket) {
            let (plan, _) = self.staged.take().unwrap();
            self.install(plan);
            self.boundary.clear();
            self.changed = true;
        }
    }

    fn cancel(&mut self, compositor: &mut GbmDrmCompositor, reject: bool) {
        let Some((plan, ticket)) = self.staged.take() else {
            return;
        };
        let cancelled = compositor.y900_cancel_manual_mode(ticket);
        if reject || !cancelled {
            self.control.reject(plan);
            if !cancelled {
                self.control.switch.untrusted = true;
            }
            self.reset_activity();
            self.changed = true;
        }
        self.boundary.clear();
    }

    pub(super) fn interrupt(&mut self, compositor: &mut GbmDrmCompositor) {
        self.acknowledge(compositor);
        self.cancel(compositor, true);
        self.changed |= self.control.cancel_restore();
        self.invalidate();
    }

    pub(super) fn frame_skipped(&mut self, compositor: &mut GbmDrmCompositor) {
        self.acknowledge(compositor);
        self.cancel(compositor, true);
    }

    pub(super) fn frame_failed(&mut self, compositor: &mut GbmDrmCompositor) {
        self.frame_skipped(compositor);
        // An unsuccessful flip leaves the previous presentation intact.
        // Invalidating it here would restart the first-frame redraw loop.
        if self.control.frame_failed(self.presented) {
            self.boundary.clear();
            self.reset_activity();
            self.changed = true;
        }
    }

    fn install(&mut self, plan: Control<DrmMode>) {
        let changed =
            self.active() != (plan.switch.enabled && !plan.switch.fault && plan.restore.is_none());
        if self.control.restore != plan.restore || changed {
            self.boundary.clear();
        }
        self.control = plan;
        if changed {
            self.reset_activity();
            if self.active() {
                self.activity.interact(get_monotonic_time());
            }
        }
    }

    pub(super) fn ipc(&self) -> niri_ipc::Y900Dfps {
        niri_ipc::Y900Dfps {
            enabled: self.control.switch.enabled,
            manual_millihz: Mode::from(self.control.manual).refresh as u32,
            fault: self.control.switch.fault,
            pending: self.control.pending(self.staged.is_some(), self.presented),
        }
    }

    pub(super) fn needs_boundary(&self) -> bool {
        self.staged.is_some() || self.control.needs_boundary()
    }

    fn active(&self) -> bool {
        self.staged.is_none()
            && self.control.switch.enabled
            && !self.control.switch.fault
            && self.control.restore.is_none()
    }

    fn reset_activity(&mut self) {
        self.activity = Activity::default();
        self.tracker = None;
    }

    pub(super) fn invalidate(&mut self) {
        self.reset_activity();
        self.boundary.clear();
        self.changed |= self.presented;
        self.presented = false;
    }

    pub(super) fn presented(&mut self) {
        self.boundary.presented();
        if !self.presented {
            self.presented = true;
            self.changed = true;
            self.activity.interact(get_monotonic_time());
        }
    }

    pub(super) fn fail(&mut self) {
        self.control.fail();
        self.boundary.clear();
        self.reset_activity();
    }

    pub(super) fn observe<E: Element>(&mut self, output: &Output, elements: &[E]) {
        if !self.active() || !self.presented {
            return;
        }
        observe_scene(
            &mut self.tracker,
            &mut self.activity,
            output,
            elements,
            get_monotonic_time(),
        );
    }
}

// Compare consecutive scenes, not swapchain buffer ages. This also
// sees direct scanout and excludes cursor-only flips.
fn observe_scene<E: Element>(
    tracker: &mut Option<OutputDamageTracker>,
    activity: &mut Activity,
    output: &Output,
    elements: &[E],
    now: Duration,
) {
    let first = tracker.is_none();
    if first {
        activity.rebase();
    }
    let tracker = tracker.get_or_insert_with(|| OutputDamageTracker::from_output(output));
    // Most tablet frames contain no cursor. Borrow the original slice in
    // that case instead of allocating another element list on every frame.
    let damage = if elements.iter().any(|e| e.kind() == Kind::Cursor) {
        let scene: Vec<_> = elements
            .iter()
            .filter(|e| e.kind() != Kind::Cursor)
            .collect();
        tracker.damage_output(1, &scene)
    } else {
        tracker.damage_output(1, elements)
    };
    if let Ok((Some(rects), _)) = damage {
        if !first {
            let areas = rects.iter().map(|r| r.size.w as u64 * r.size.h as u64);
            activity.damage_regions(now, areas);
        }
    }
}

pub(super) fn on_input(event: &InputEvent<LibinputInputBackend>, state: &mut State) {
    use InputEvent::*;
    if !matches!(
        event,
        TouchDown { .. }
            | TouchMotion { .. }
            | PointerAxis { .. }
            | GestureSwipeBegin { .. }
            | GestureSwipeUpdate { .. }
            | GesturePinchBegin { .. }
            | GesturePinchUpdate { .. }
    ) {
        return;
    }
    let tty = state.backend.tty();
    if tty.dfps.is_none()
        || !state.niri.monitors_active
        || state.niri.is_locking_or_locked()
        || state.niri.output_state.len() != 1
    {
        return;
    }
    for device in tty.devices.values_mut() {
        for surface in device.surfaces.values_mut() {
            if let Some(panel) = &mut surface.dfps {
                if panel.active() {
                    panel.activity.interact(get_monotonic_time());
                }
            }
        }
    }
}

impl Tty {
    // Called before the next redraw so a busy stream of frames cannot starve
    // the transaction between frame_submitted() and queue_frame().
    pub(crate) fn update_y900_dfps(&mut self, niri: &mut Niri) {
        let Some(driver) = &mut self.dfps else { return };
        let allowed = self.session.is_active()
            && niri.monitors_active
            && !niri.is_locking_or_locked()
            && niri.output_state.len() == 1;
        let mut publish = false;
        let mut wake = None;
        let mut redraw = None;
        for (&node, device) in &mut self.devices {
            for (&crtc, surface) in &mut device.surfaces {
                #[cfg(feature = "y900-render")]
                if surface.render_busy() {
                    continue;
                }
                let Some(panel) = &mut surface.dfps else {
                    continue;
                };
                let compositor = &mut surface.compositor;
                panel.acknowledge(compositor);
                let available = allowed && device.drm.is_active();
                if !available {
                    panel.cancel(compositor, true);
                    panel.changed |= panel.control.cancel_restore();
                    panel.paused = true;
                    panel.boundary.clear();
                    panel.reset_activity();
                } else if mem::take(&mut panel.paused) {
                    // A lock surface or a second monitor is not the first
                    // sample of an idle desktop. Allow a fresh short hold.
                    panel.activity.interact(get_monotonic_time());
                }
                let Some((output, state)) = niri.output_state.iter_mut().find(|(output, _)| {
                    output
                        .user_data()
                        .get::<TtyOutputState>()
                        .is_some_and(|id| id.node == node && id.crtc == crtc)
                }) else {
                    continue;
                };
                let mode = compositor.current_mode();
                if mem::take(&mut panel.changed) {
                    publish = true;
                    if panel.presented && output.current_mode() != Some(Mode::from(mode)) {
                        output.change_current_state(Some(Mode::from(mode)), None, None, None);
                        output.set_preferred(Mode::from(mode));
                        state.frame_clock = FrameClock::new(Some(refresh_interval(mode)), false);
                    }
                }
                if !available || !panel.needs_boundary() {
                    continue;
                }
                let now = get_monotonic_time();
                let deadline = if panel.active() {
                    panel.activity.fast_until(now)
                } else {
                    None
                };
                let target = panel.control.restore.unwrap_or(if deadline.is_some() {
                    panel.fast
                } else {
                    panel.slow
                });
                wake = deadline;
                let waiting = matches!(state.redraw_state, RedrawState::WaitingForVBlank { .. });
                if panel.staged.is_some()
                    || !panel.presented
                    || mode != compositor.pending_mode()
                    || compositor.surface().commit_pending()
                    || (mode != target && (waiting || panel.boundary.blocked(now)))
                {
                    // A pending manual mode needs a real frame. Don't wait
                    // forever for damage from a client on a static screen.
                    let (first, end) = panel.boundary.wait(now);
                    if first && (!waiting || panel.staged.is_some()) {
                        compositor.reset_buffer_ages();
                        redraw = Some(output.clone());
                    }
                    if let Some(end) = end {
                        wake = Some(wake.map_or(end, |h| h.min(end)));
                    } else {
                        panel.cancel(compositor, true);
                        panel.fail();
                        publish = true;
                        wake = None;
                        warn!("Y900 DFPS stopped: no settled display boundary");
                    }
                    continue;
                }
                if mode != panel.fast && mode != panel.slow {
                    panel.fail();
                    wake = None;
                    publish = true;
                    continue;
                }
                if mode == target {
                    panel.boundary.clear();
                    if panel.control.restore.is_some() {
                        panel.control.finish_restore();
                        publish = true;
                    }
                } else {
                    let result = panel
                        .control
                        .transition(kernel_count, || compositor.y900_try_seamless_mode(target));
                    if result.is_err() && !panel.control.switch.fault {
                        // Smithay still owns a frame despite the idle redraw
                        // state. Retry only after presentation, never on each
                        // unrelated event, and keep the original deadline.
                        panel.boundary.queue_busy();
                        let (first, end) = panel.boundary.wait(now);
                        if first {
                            compositor.reset_buffer_ages();
                            redraw = Some(output.clone());
                        }
                        wake = end.map(|end| wake.map_or(end, |h| h.min(end)));
                        continue;
                    }
                    panel.boundary.clear();
                    if result.is_ok() {
                        debug!(
                            "Y900 DFPS {} -> {} Hz, blocking transaction {:?}, verified={}",
                            mode.vrefresh(),
                            target.vrefresh(),
                            get_monotonic_time().saturating_sub(now),
                            !panel.control.switch.fault
                        );
                    }
                    if panel.control.switch.fault {
                        panel.reset_activity();
                        wake = None;
                        publish = true;
                        warn!("Y900 DFPS stopped, no modeset fallback: {result:?}, hardware untrusted: {}", panel.control.switch.untrusted);
                    }
                    // The DRM state has advanced on Ok even in case of a late
                    // hardware failure. Publish the KMS mode *and* the fault.
                    match result {
                        Ok(()) => {
                            // Clients may invalidate entire buffers upon receiving a
                            // mode notification. Establish a new comparison baseline.
                            panel.tracker = None;
                            output.change_current_state(Some(Mode::from(target)), None, None, None);
                            state.frame_clock =
                                FrameClock::new(Some(refresh_interval(target)), false);
                            publish = true;
                        }
                        Err(_) => continue,
                    }
                }
            }
        }
        if let Some(output) = redraw {
            niri.queue_redraw(&output);
        }
        if !driver.schedule(niri, wake) {
            warn!("Y900 DFPS timer unavailable, stopping");
            for surface in self
                .devices
                .values_mut()
                .flat_map(|d| d.surfaces.values_mut())
            {
                if let Some(panel) = &mut surface.dfps {
                    panel.cancel(&mut surface.compositor, true);
                    panel.fail();
                }
            }
            publish = true;
        }
        if publish {
            self.refresh_ipc_outputs(niri);
        }
    }
}
