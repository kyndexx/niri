//! Session-only composition at half size. Never change the DRM mode or the
//! logical output. Only frame_submitted acknowledges which size reached KMS.
use niri_ipc::Y900Render;

use super::*;

fn geometry(half: bool) -> [u64; 8] {
    let (w, h) = if half { (1920, 1280) } else { (3840, 2560) };
    [0, 0, w << 16, h << 16, 0, 0, 3840, 2560]
}

// Read KMS only at a transition, never on ordinary frames. Reject disagreement
// with the submitted primary, including a GPU-upscaled native framebuffer.
fn verify(drm: &DrmDevice, compositor: &GbmDrmCompositor, half: bool) -> anyhow::Result<()> {
    let (fb, format) = compositor
        .idle_composited_primary()
        .context("primary not settled")?;
    let surface = compositor.surface();
    let crtc = drm.get_crtc(surface.crtc())?;
    ensure!(format.code == Fourcc::Argb8888 && format.modifier != Modifier::Invalid);
    ensure!(crtc.framebuffer() == Some(fb) && crtc.mode() == Some(compositor.current_mode()));
    ensure!(compositor.current_mode().vrefresh() == 120 && !compositor.vrr_enabled());
    let plane = drm.get_plane(surface.plane())?;
    ensure!(plane.crtc() == Some(surface.crtc()) && plane.framebuffer() == Some(fb));
    let props = drm.get_properties(surface.plane())?;
    let names = [
        "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H",
    ];
    let mut found = [None; 8];
    for (key, value) in props.into_iter() {
        let info = drm.get_property(key)?;
        if let Some(i) = names
            .iter()
            .position(|s| s.as_bytes() == info.name().to_bytes())
        {
            found[i] = Some(value);
        }
    }
    ensure!(
        found == geometry(half).map(Some),
        "unexpected primary dimensions"
    );
    Ok(())
}

pub(super) fn supported() -> bool {
    !cfg!(any(feature = "y900-half-lab", feature = "y900-test-only"))
        && [
            "NIRI_Y900_HALF_LAB",
            "NIRI_Y900_TEST_ONLY",
            "NIRI_Y900_RENDER_SCRATCH",
        ]
        .iter()
        .all(|k| std::env::var_os(k).is_none())
        && std::fs::read_to_string("/sys/module/msm/parameters/y900_test_only_safe")
            .is_ok_and(|s| s.trim() == "Y")
        && std::fs::read_to_string("/sys/module/msm/parameters/y900_2x_checks")
            .is_ok_and(|s| s.trim().parse::<u64>().is_ok())
}

#[derive(Default)]
pub(super) struct Policy {
    pub(super) status: Y900Render,
    published: Y900Render,
    want_half: bool,
    preparing: bool,
    redraw: bool,
    reconfigure: bool,
    deadline: Option<Duration>,
    retried_native: bool,
}

impl Policy {
    fn busy(&self) -> bool {
        self.status.pending || self.status.half
    }

    fn request(&mut self, half: bool) -> bool {
        if half && !self.status.available {
            return false;
        }
        if half || self.busy() {
            self.want_half = half;
            self.status.available = false;
            self.status.pending = true;
            self.preparing = false;
            self.redraw = true;
            self.retried_native = false;
            self.deadline = None;
        }
        true
    }

    pub(super) fn restore(&mut self, reconfigure: bool) {
        self.reconfigure |= reconfigure;
        if self.want_half {
            self.request(false);
        }
    }

    pub(super) fn submitted(&mut self, drm: &DrmDevice, compositor: &GbmDrmCompositor) {
        let half = compositor.y900_half_presented();
        if (self.status.pending || self.status.half != half) && self.want_half == half {
            if let Err(err) = verify(drm, compositor, half) {
                warn!("Y900 rendering readback failed: {err}");
                self.failed();
                return;
            }
        }
        self.presented(half);
    }

    fn presented(&mut self, half: bool) {
        self.status.half = half;
        if self.want_half == half {
            self.status.pending = false;
            self.redraw = false;
            self.preparing = false;
            self.deadline = None;
        } else {
            // An older in-flight frame or the forced native preparation.
            self.status.pending = true;
            self.redraw = true;
        }
    }

    pub(super) fn failed(&mut self) {
        if !self.busy() {
            return;
        }
        self.status.fault = true;
        self.status.available = false;
        // A failed half frame requests a native redraw. A transient failure
        // on that native path gets one retry with fresh swapchain buffers.
        self.status.pending = self.want_half || !self.retried_native;
        self.redraw = self.status.pending;
        self.retried_native = !self.want_half;
        self.want_half = false;
        self.deadline = None;
    }

    fn advance(&mut self, compositor: &mut GbmDrmCompositor) -> bool {
        if !self.redraw {
            return false;
        }
        self.redraw = false;
        if self.want_half && compositor.idle_composited_primary().is_none() && !self.preparing {
            // The previous frame may have used direct scanout, overlays or
            // a hardware cursor. Establish one native AR24 primary first.
            self.preparing = true;
        } else if let Err(err) = compositor.y900_set_half_render(self.want_half) {
            warn!("Y900 rendering target rejected: {err}");
            self.failed();
            if !self.redraw {
                return false;
            }
            self.redraw = false;
            if let Err(err) = compositor.y900_set_half_render(false) {
                warn!("Y900 native recovery unavailable: {err}");
                self.failed();
                return false;
            }
        }
        if self.retried_native {
            compositor.reset_buffers();
        }
        compositor.reset_buffer_ages();
        true
    }
}

impl Surface {
    pub(super) fn render_busy(&self) -> bool {
        self.render_policy.as_ref().is_some_and(Policy::busy)
    }
}

impl Tty {
    pub(crate) fn request_y900_render(&mut self, niri: &mut Niri, half: bool) -> bool {
        self.update_y900_render(niri);
        let accepted = self
            .devices
            .values_mut()
            .flat_map(|d| d.surfaces.values_mut())
            .filter_map(|s| s.render_policy.as_mut())
            .any(|r| r.request(half));
        if accepted {
            self.update_y900_render(niri);
        }
        accepted
    }

    pub(crate) fn update_y900_render(&mut self, niri: &mut Niri) {
        if self.dfps.is_none() {
            return;
        }
        let active = self.session.is_active() && niri.monitors_active;
        let single = active && !niri.is_locking_or_locked() && niri.output_state.len() == 1;
        let mut publish = false;
        let mut reconfigure = false;
        for (&node, device) in &mut self.devices {
            for (&crtc, surface) in &mut device.surfaces {
                let Some(policy) = &mut surface.render_policy else {
                    continue;
                };
                let Some((output, state)) = niri.output_state.iter().find(|(output, _)| {
                    output
                        .user_data()
                        .get::<TtyOutputState>()
                        .is_some_and(|id| id.node == node && id.crtc == crtc)
                }) else {
                    continue;
                };
                let compositor = &mut surface.compositor;
                let ready = single
                    && device.drm.is_active()
                    && surface.dfps.as_ref().is_some_and(|panel| {
                        let p = panel.ipc();
                        !p.enabled && !p.pending && !p.fault && p.manual_millihz == 120000
                    })
                    && self
                        .config
                        .borrow()
                        .outputs
                        .find(&surface.name)
                        .is_none_or(|c| {
                            c.is_vrr_always_off() && c.color_lut.is_none() && c.modeline.is_none()
                        })
                    && compositor.current_mode().vrefresh() == 120
                    && compositor.current_mode() == compositor.pending_mode()
                    && !compositor.surface().commit_pending()
                    && !compositor.vrr_enabled()
                    && !surface.ipc_color_pending
                    && compositor.current_color_state().hdr_metadata.is_none();
                if !active {
                    policy.deadline = None;
                }
                if !ready {
                    policy.restore(false);
                }
                if policy.status.pending && active && device.drm.is_active() {
                    let now = get_monotonic_time();
                    if let Some(end) = policy.deadline {
                        if now >= end {
                            warn!("Y900 rendering transition timed out");
                            policy.failed();
                        }
                    } else {
                        // A single event-loop wake also covers a lost KMS event on an idle screen.
                        let delay = Duration::from_millis(950);
                        if niri
                            .event_loop
                            .insert_source(Timer::from_duration(delay), |_, _, _| {
                                TimeoutAction::Drop
                            })
                            .is_ok()
                        {
                            policy.deadline = Some(now + delay);
                        } else {
                            policy.failed();
                        }
                    }
                    if !matches!(state.redraw_state, RedrawState::WaitingForVBlank { .. })
                        && policy.advance(compositor)
                    {
                        let output = output.clone();
                        niri.queue_redraw(&output);
                    }
                }
                if !policy.busy() && active && mem::take(&mut policy.reconfigure) {
                    reconfigure = true;
                }
                policy.status.available = ready && !policy.busy() && !policy.status.fault;
                if policy.status != policy.published {
                    publish = true;
                    policy.published = policy.status;
                }
            }
        }
        if reconfigure {
            self.on_output_config_changed(niri);
            niri.queue_redraw_all();
        } else if publish {
            self.refresh_ipc_outputs(niri);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible() -> Policy {
        let mut p = Policy::default();
        p.status.available = true;
        p
    }

    #[test]
    fn preparation_does_not_claim_half_before_a_matching_flip() {
        let mut p = eligible();
        assert!(p.request(true));
        assert!(!p.request(true));
        p.presented(false);
        assert!(!p.status.half && p.status.pending && p.redraw);
        p.presented(true);
        assert!(p.status.half && !p.status.pending && !p.redraw);
        assert!(p.request(false));
        assert!(p.status.half && p.status.pending);
        p.presented(false);
        assert!(!p.busy());
    }

    #[test]
    fn cancellation_accepts_an_inflight_half_flip_without_reenabling_it() {
        let mut p = eligible();
        assert!(p.request(true));
        p.restore(true);
        p.presented(true);
        assert!(!p.want_half && p.status.half && p.status.pending && p.redraw);
        p.presented(false);
        assert!(!p.busy() && p.reconfigure);
    }

    #[test]
    fn failure_requests_one_fresh_native_retry_then_waits_for_explicit_restore() {
        let mut p = eligible();
        assert!(p.request(true));
        p.presented(true);
        p.failed();
        assert!(p.status.half && p.status.fault && !p.want_half && p.redraw);
        p.failed();
        assert!(p.redraw && p.retried_native);
        p.failed();
        assert!(p.status.half && !p.status.pending && !p.redraw);
        assert!(!p.request(true));
        assert!(p.request(false));
        p.presented(false);
        assert!(p.status.fault && !p.busy());
        assert!(!p.request(true));
    }

    #[test]
    fn unready_panel_cannot_enter_and_native_errors_do_not_poison_policy() {
        let mut p = Policy::default();
        assert!(!p.request(true));
        p.failed();
        assert!(p.request(false));
        assert_eq!(p.status, Y900Render::default());
    }

    #[test]
    fn kms_source_uses_fixed_point_but_destination_remains_native() {
        assert_eq!(
            geometry(true),
            [0, 0, 1920 << 16, 1280 << 16, 0, 0, 3840, 2560]
        );
        assert_eq!(
            geometry(false),
            [0, 0, 3840 << 16, 2560 << 16, 0, 0, 3840, 2560]
        );
    }
}
