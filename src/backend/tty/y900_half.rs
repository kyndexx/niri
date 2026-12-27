//! Two flips on a private VT. No settings, timers that start a trial, or retries.
//! The external VT watchdog remains mandatory even when this event loop stalls.
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

use calloop::{generic::Generic, Interest, Mode as PollMode, PostAction};
use smithay::backend::drm::compositor::Y900HalfTicket;
use smithay::desktop::layer_map_for_output;

use super::*;
use crate::layout::LayoutElement as _;
use crate::niri::LockRenderState;
use crate::utils::with_toplevel_role;

#[cfg(feature = "y900-lab-fixture")]
#[path = "../../tests/test_input_backend.rs"]
mod fixture;

#[cfg(feature = "y900-lab-fixture")]
fn portrait_fixture(state: &mut State) -> anyhow::Result<()> {
    use fixture::{TestInputBackend, TestTouchDownEvent, TestTouchFrameEvent, TestTouchUpEvent};
    use smithay::backend::input::{InputEvent, InputTime, TouchSlot};

    // No system input device or configurable target. Only dispatch to this
    // compositor after verifying the isolated card and its actual scanout.
    runtime()?;
    let tty = state.backend.tty();
    let trial = tty.half.as_ref().context("no fixture frame")?;
    ensure!(
        trial.held
            && trial.half_seq.is_some()
            && trial.restore_queued.is_none()
            && !trial.contact
            && std::time::Instant::now() < trial.deadline
            && trial.pid == card_pid()?
            && std::env::var_os(PORTRAIT).is_some(),
        "inactive portrait fixture"
    );
    check_scene(&state.niri, &trial.output, trial.pid)?;
    let id = check_route(tty, &trial.output)?;
    tty.devices[&id.node].surfaces[&id.crtc]
        .compositor
        .y900_verify_half(&trial.ticket)?;
    let slot = TouchSlot::from(Some(0));
    let time = InputTime::from_micros(get_monotonic_time().as_micros() as u64);
    let frame = || InputEvent::<TestInputBackend>::TouchFrame {
        event: TestTouchFrameEvent { time },
    };
    info!("Y900_HALF_SYNTHETIC");
    state.process_input_event(InputEvent::<TestInputBackend>::TouchDown {
        event: TestTouchDownEvent {
            time,
            slot,
            location: (1091., 727.).into(),
        },
    });
    state.process_input_event(frame());
    state.process_input_event(InputEvent::<TestInputBackend>::TouchUp {
        event: TestTouchUpEvent { time, slot },
    });
    state.process_input_event(frame());
    Ok(())
}

const KEY: &str = "NIRI_Y900_HALF_LAB";
const PROBE: &str = "NIRI_Y900_PRIVATE_PROBE";
const STATIC: &str = "NIRI_Y900_STATIC_POWER";
const PORTRAIT: &str = "NIRI_Y900_PORTRAIT";
const STATIC_HOLD: Duration = Duration::from_secs(168);
const REQUEST: &str = "1920x1280";
const LIMIT: Duration = Duration::from_millis(500);
// The kernel predicts the first active scanline from the current line.
// Bound the possible lead by one blanking interval of this exact mode.
const BLANK: Duration = Duration::from_nanos((2860 - 2560) * 4180 * 1_000_000 / 1_434_576);

pub(crate) fn requested() -> bool {
    std::env::var_os(KEY).is_some() || std::env::var_os(PROBE).is_some()
}

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn runtime() -> anyhow::Result<PathBuf> {
    let path = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("runtime")?);
    let parent = path.parent().context("runtime parent")?;
    ensure!(
        uid() != 0
            && path.canonicalize()? == path
            && path == parent.join("xdg")
            && parent.parent() == Some(Path::new("/run/y900-display-niri"))
            && parent
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("private-")),
        "not an isolated runtime"
    );
    for dir in [parent, path.as_path()] {
        let m = dir.symlink_metadata()?;
        ensure!(
            m.is_dir() && m.uid() == uid() && m.mode() & 0o7777 == 0o700,
            "unsafe directory"
        );
    }
    for (name, value) in [
        ("XDG_VTNR", "8"),
        ("XDG_SEAT", "seat0"),
        ("XDG_SESSION_TYPE", "wayland"),
        ("NIRI_DISABLE_SYSTEM_MANAGER_NOTIFY", "1"),
    ] {
        ensure!(
            std::env::var(name).as_deref() == Ok(value),
            "lab environment mismatch"
        );
    }
    ensure!(std::env::var_os("NIRI_Y900_DFPS").is_none(), "DFPS active");
    if let Some(orientation) = std::env::var_os(PORTRAIT) {
        ensure!(
            orientation == "90" && std::env::var_os(STATIC).is_none(),
            "unexpected portrait trial"
        );
    }
    if std::env::var_os(PROBE).is_some() {
        ensure!(
            cfg!(feature = "y900-test-only")
                && std::env::var_os(STATIC).is_none()
                && std::env::var(PROBE).as_deref() == Ok(REQUEST)
                && std::env::var_os(KEY).is_none()
                && std::env::var("NIRI_Y900_TEST_ONLY").as_deref() == Ok(REQUEST)
                && std::env::var("NIRI_Y900_RENDER_SCRATCH").as_deref() == Ok("1"),
            "not an isolated rendered probe"
        );
    } else {
        ensure!(
            std::env::var(KEY).as_deref() == Ok(REQUEST)
                && std::env::var_os(STATIC).is_none_or(|s| s == "168")
                && std::env::var_os("NIRI_Y900_TEST_ONLY").is_none()
                && std::env::var_os("NIRI_Y900_RENDER_SCRATCH").is_none(),
            "not an isolated half trial"
        );
    }
    ensure!(
        fs::read_to_string("/sys/class/tty/tty0/active")?.trim() == "tty8",
        "inactive VT"
    );
    Ok(path)
}

fn parse_pid(bytes: &[u8]) -> Option<i32> {
    let s = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if s.len() > 10 || s.first() == Some(&b'0') || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s)
        .ok()?
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 1)
}

fn card_pid() -> anyhow::Result<i32> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(runtime()?.join("y900-lab-card.pid"))?;
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && m.uid() == uid()
            && m.nlink() == 1
            && m.mode() & 0o7777 == 0o600
            && (1..=11).contains(&m.len()),
        "unsafe card pid"
    );
    let mut bytes = Vec::new();
    file.take(12).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == m.len(), "changed pid");
    parse_pid(&bytes).context("invalid card pid")
}

fn valid_request(bytes: &[u8]) -> bool {
    bytes == REQUEST.as_bytes()
}

pub(super) fn listen(handle: &LoopHandle<'static, State>) -> anyhow::Result<()> {
    if !requested() {
        return Ok(());
    }
    let probe = std::env::var_os(PROBE).is_some();
    let path = runtime()?.join(if probe {
        "y900-test-once"
    } else {
        "y900-half-once"
    });
    let socket = UnixDatagram::bind(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    socket.set_nonblocking(true)?;
    let source = Generic::new(socket, Interest::READ, PollMode::Level);
    handle
        .insert_source(source, move |_, socket, state| {
            // One extra byte makes every overlong/truncated datagram invalid.
            let mut bytes = [0; REQUEST.len() + 1];
            let valid = match socket.recv(&mut bytes) {
                Ok(n) => valid_request(&bytes[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                Err(_) => false,
            };
            let removed = fs::remove_file(&path).is_ok();
            if valid && removed {
                if probe {
                    #[cfg(feature = "y900-test-only")]
                    match private_probe(state) {
                        Ok(()) => info!("Y900 TEST_ONLY passed for 1920x1280 -> 3840x2560; rendered=true; no flip"),
                        Err(e) => warn!("Y900 TEST_ONLY unavailable or failed: {e:#}"),
                    }
                    return Ok(PostAction::Remove);
                }
                if let Err(e) = state.backend.tty().start_half(&mut state.niri) {
                    warn!("Y900_HALF_REJECTED {e}");
                }
            } else {
                warn!("Y900_HALF_REJECTED invalid request");
            }
            Ok(PostAction::Remove)
        })
        .map_err(|_| anyhow!("lab socket registration failed"))?;
    if probe {
        info!("Y900_TEST_READY");
    } else {
        info!("Y900_HALF_READY");
    }
    Ok(())
}

#[cfg(feature = "y900-test-only")]
fn private_probe(state: &mut State) -> anyhow::Result<()> {
    let output = state.niri.output_state.keys().next().context("no output")?;
    check_scene(&state.niri, output, card_pid()?)?;
    super::y900_probe::probe(state.backend.tty(), &state.niri, true)
}

fn check_scene(niri: &Niri, output: &Output, pid: i32) -> anyhow::Result<()> {
    let debug = &niri.config.borrow().debug;
    ensure!(
        !niri.is_session_instance
            && !debug.dbus_interfaces_in_non_session_instances
            && niri.config.borrow().animations.off
            && debug.disable_direct_scanout
            && debug.disable_cursor_plane
            && !debug.enable_overlay_planes
            && debug.disable_10bit_output,
        "unsafe lab settings"
    );
    ensure!(
        niri.half_lab_clients == 1
            && niri.unmapped_windows.is_empty()
            && niri.unmapped_layer_surfaces.is_empty()
            && layer_map_for_output(output).layers().next().is_none(),
        "unexpected client or layer"
    );
    let mut windows = niri.layout.windows();
    let (monitor, card) = windows.next().context("card missing")?;
    ensure!(
        monitor.is_some()
            && windows.next().is_none()
            && card.is_focused()
            && !card.is_minimized()
            && card.sizing_mode().is_fullscreen()
            && card.pending_sizing_mode().is_fullscreen()
            && card
                .credentials()
                .is_some_and(|c| c.pid == pid && c.uid == uid())
            && with_toplevel_role(card.toplevel(), |r| r.title.as_deref()
                == Some("Y900 Display Lab")),
        "expected one focused fullscreen lab card"
    );
    ensure!(
        !niri.is_locking_or_locked()
            && niri.monitors_active
            && !niri.screenshot_ui.is_open()
            && !niri.hotkey_overlay.is_open()
            && !niri.exit_confirm_dialog.is_open()
            && niri.image_copy_sessions.is_empty()
            && niri.image_copy_cursor_sessions.is_empty(),
        "lock, power or capture change"
    );
    #[cfg(feature = "xdp-gnome-screencast")]
    ensure!(
        niri.casting.casts.is_empty() && niri.casting.pending_dynamic_casts.is_empty(),
        "casting"
    );
    let state = niri.output_state.get(output).context("missing output")?;
    let orientation = if std::env::var_os(PORTRAIT).is_some() {
        Transform::_90
    } else {
        Transform::Normal
    };
    ensure!(
        niri.output_state.len() == 1
            && output.current_transform() == orientation
            && output.current_scale().fractional_scale() == 2.5
            && state.lock_surface.is_none()
            && matches!(state.lock_render_state, LockRenderState::Unlocked)
            && !state.unfinished_animations_remain
            && !state.hdr_scanout_active
            && !state.frame_clock.vrr(),
        "not a stable isolated SDR scene"
    );
    Ok(())
}

pub(super) struct Trial {
    output: Output,
    pid: i32,
    ticket: Y900HalfTicket,
    deadline: std::time::Instant,
    queued: Duration,
    restore_queued: Option<Duration>,
    half_seq: Option<u32>,
    held: bool,
    contact: bool,
}

fn valid_completion(
    queued: Duration,
    at: Duration,
    now: Duration,
    half: Option<u32>,
    seq: u32,
) -> bool {
    now >= queued
        && at >= queued
        && at <= now.saturating_add(BLANK)
        && now.saturating_sub(queued) < LIMIT
        && half.is_none_or(|previous| (1..=60).contains(&seq.wrapping_sub(previous)))
}

fn wait_for_flip() -> RedrawState {
    RedrawState::WaitingForVBlank {
        redraw_needed: false,
        slot: FrameSlot::Closed,
    }
}

fn completion(trial: &Trial, seq: u32, at: Duration, now: Duration) -> bool {
    if trial.held {
        let (Some(first), Some(queued)) = (trial.half_seq, trial.restore_queued) else {
            return false;
        };
        // Idle CRTCs need not count every tick when interrupts are masked.
        // Both flips still require matching user_data and fresh timestamps.
        (1..=20_500).contains(&seq.wrapping_sub(first))
            && valid_completion(queued, at, now, None, seq)
    } else {
        valid_completion(trial.queued, at, now, trial.half_seq, seq)
    }
}

fn check_route(tty: &Tty, output: &Output) -> anyhow::Result<TtyOutputState> {
    ensure!(
        tty.is_active()
            && tty
                .devices
                .values()
                .map(|d| d.surfaces.len())
                .sum::<usize>()
                == 1,
        "inactive or multiple outputs"
    );
    #[cfg(feature = "y900-dfps")]
    ensure!(tty.dfps.is_none(), "DFPS active");
    let id = *output
        .user_data()
        .get::<TtyOutputState>()
        .context("no route")?;
    let dev = tty.devices.get(&id.node).context("missing device")?;
    let s = dev.surfaces.get(&id.crtc).context("missing surface")?;
    ensure!(
        dev.render_node == Some(tty.primary_render_node)
            && !s.compositor.vrr_enabled()
            && !s.ipc_color_pending
            && s.last_blend == Some(None)
            && s.color_lut.last_active_path.is_none()
            && s.client_gamma.is_none()
            && s.pending_gamma_change.is_none(),
        "GPU or color state changed"
    );
    ensure!(
        fs::read_to_string("/etc/tb522fu/board")?.trim() == "lenovo-tb522fu"
            && needs_dsi_handoff(
                &fs::read("/sys/firmware/devicetree/base/compatible")?,
                &s.name.connector
            ),
        "not the Y900 panel"
    );
    let drm = s.compositor.surface();
    let mode = drm.current_mode();
    ensure!(
        drm.is_active()
            && !drm.is_legacy()
            && !drm.commit_pending()
            && drm.crtc() == id.crtc
            && drm.current_connectors().into_iter().eq([s.connector])
            && mode.size() == (3840, 2560)
            && mode.clock() == 1_434_576
            && mode.hsync() == (4000, 4052, 4180)
            && mode.vsync() == (2586, 2588, 2860)
            && mode.hskew() == 0
            && mode.vscan() == 0
            && mode.flags().is_empty()
            && mode.vrefresh() == 120
            && output.current_mode() == Some(Mode::from(mode))
            && drm.device_fd().get_crtc(id.crtc)?.mode() == Some(mode),
        "not fixed native 120"
    );
    Ok(id)
}

impl Tty {
    // A real down on the card ends the portrait hold. The return transaction
    // rechecks the live half-size FB before input can cause a new drawing.
    // Delivery to the client and its ordinary redraw are left intact.
    pub(crate) fn portrait_contact(&mut self, niri: &mut Niri) {
        let Some(trial) = &mut self.half else {
            return;
        };
        if trial.held && trial.restore_queued.is_none() && std::env::var_os(PORTRAIT).is_some() {
            trial.contact = true;
            info!("Y900_HALF_CONTACT");
            if let Err(err) = self.restore_half(niri) {
                self.abort_half(&err.to_string());
            }
        }
    }

    fn start_half(&mut self, niri: &mut Niri) -> anyhow::Result<()> {
        ensure!(self.half.is_none(), "already pending");
        let output = niri
            .output_state
            .keys()
            .next()
            .context("no output")?
            .clone();
        let pid = card_pid()?;
        check_scene(niri, &output, pid)?;
        let id = check_route(self, &output)?;
        let state = niri.output_state.get_mut(&output).unwrap();
        ensure!(
            matches!(state.redraw_state, RedrawState::Idle),
            "wait for idle"
        );
        let s = self
            .devices
            .get_mut(&id.node)
            .unwrap()
            .surfaces
            .get_mut(&id.crtc)
            .unwrap();
        let (_, format) = s
            .compositor
            .idle_composited_primary()
            .context("not an idle primary")?;
        ensure!(
            format.code == Fourcc::Argb8888 && format.modifier != Modifier::Invalid,
            "expected AR24"
        );

        // Register before submission. This deadline never queues a frame.
        let deadline = std::time::Instant::now() + LIMIT;
        niri.event_loop
            .insert_source(Timer::from_deadline(deadline), |_, _, state| {
                let tty = state.backend.tty();
                if !tty.half.as_ref().is_some_and(|trial| trial.held) {
                    tty.abort_half("deadline");
                }
                TimeoutAction::Drop
            })
            .map_err(|_| anyhow!("deadline unavailable"))?;
        let mut gpu = self
            .gpu_manager
            .single_renderer(&self.primary_render_node)
            .context("missing renderer")?;
        let renderer = gpu.as_gles_renderer();
        let elements = niri.render_to_vec(
            RenderCtx {
                renderer,
                target: RenderTarget::Screencast,
                xray: None,
            },
            &output,
            false,
        );
        ensure!(!elements.is_empty(), "empty scene");
        let state = niri.output_state.get_mut(&output).unwrap();
        let queued = get_monotonic_time();
        let ticket = s.compositor.y900_queue_half(
            renderer,
            output.current_scale().fractional_scale(),
            output.current_transform(),
            &elements,
            deadline,
            (OutputPresentationFeedback::new(&output), queued),
        )?;
        state.redraw_state = wait_for_flip();
        self.half = Some(Trial {
            output,
            pid,
            ticket,
            deadline,
            queued,
            restore_queued: None,
            half_seq: None,
            held: false,
            contact: false,
        });
        info!("Y900_HALF_QUEUED");
        Ok(())
    }

    // Never replay a prior card after a lock, DPMS, VT or topology change.
    // The pending/current buffers themselves remain owned by Smithay.
    pub(super) fn abort_half(&mut self, why: &str) {
        if self.half.take().is_some() {
            for s in self
                .devices
                .values_mut()
                .flat_map(|d| d.surfaces.values_mut())
            {
                s.compositor.reset_buffer_ages();
            }
            warn!("Y900_HALF_UNKNOWN {why}");
        }
    }

    pub(super) fn half_boundary(
        &mut self,
        niri: &mut Niri,
        output: &Output,
        submitted: Option<Duration>,
        seq: u32,
        at: Duration,
    ) {
        let state = niri.output_state.get_mut(output).unwrap();
        let RedrawState::WaitingForVBlank {
            redraw_needed,
            slot: FrameSlot::Closed,
        } = state.redraw_state
        else {
            self.abort_half("lost queue ownership");
            return;
        };
        state.redraw_state = RedrawState::Idle;
        let ok = self.half.as_ref().is_some_and(|trial| {
            let expected = if trial.half_seq.is_some() {
                trial.restore_queued
            } else {
                Some(trial.queued)
            };
            submitted == expected && submitted.is_some_and(|queued| at >= queued)
        });
        if ok {
            state.last_drm_sequence = Some(seq);
            state.frame_clock.presented(at);
        }
        // Only a return already submitted on touch can have queued client
        // damage. Never replay a frame to satisfy that damage.
        let returning = self
            .half
            .as_ref()
            .is_some_and(|t| t.contact && t.restore_queued.is_some());
        if !ok || (redraw_needed && !returning) {
            self.abort_half("failed flip or scene changed");
            if redraw_needed {
                niri.queue_redraw(output);
            }
            return;
        }
        match self.advance_half(niri, output, seq, at) {
            Ok(true) => {
                self.half = None;
                info!("Y900_HALF_RESTORED");
                niri.send_frame_callbacks(output, true);
            }
            Ok(false) => (),
            Err(err) => self.abort_half(&err.to_string()),
        }
        if redraw_needed {
            niri.queue_redraw(output);
        }
    }

    fn advance_half(
        &mut self,
        niri: &mut Niri,
        output: &Output,
        seq: u32,
        at: Duration,
    ) -> anyhow::Result<bool> {
        let trial = self.half.as_ref().context("missing trial")?;
        ensure!(
            &trial.output == output
                && std::time::Instant::now() < trial.deadline
                && completion(trial, seq, at, get_monotonic_time()),
            "late or uncorrelated event"
        );
        ensure!(card_pid()? == trial.pid, "card changed");
        check_scene(niri, output, trial.pid)?;
        let id = check_route(self, output)?;
        let trial = self.half.as_mut().unwrap();
        let comp = &mut self
            .devices
            .get_mut(&id.node)
            .unwrap()
            .surfaces
            .get_mut(&id.crtc)
            .unwrap()
            .compositor;
        if trial.half_seq.is_some() {
            comp.y900_verify_native(&trial.ticket)?;
            return Ok(true);
        }
        comp.y900_verify_half(&trial.ticket)?;
        trial.half_seq = Some(seq);
        let mut hold = Duration::from_millis(120);
        let portrait = std::env::var_os(PORTRAIT).is_some();
        if std::env::var_os(STATIC).is_some() || portrait {
            comp.y900_hold_static(&mut trial.ticket)?;
            trial.held = true;
            hold = if portrait {
                Duration::from_secs(12)
            } else {
                STATIC_HOLD
            };
            trial.deadline = std::time::Instant::now() + hold + LIMIT;
            niri.event_loop
                .insert_source(Timer::from_deadline(trial.deadline), |_, _, state| {
                    state.backend.tty().abort_half("static deadline");
                    TimeoutAction::Drop
                })
                .map_err(|_| anyhow!("static deadline unavailable"))?;
        }
        info!("Y900_HALF_PRESENTED");
        #[cfg(feature = "y900-lab-fixture")]
        if portrait && std::env::var("NIRI_Y900_PORTRAIT_FIXTURE").as_deref() == Ok("1") {
            niri.event_loop
                .insert_source(
                    Timer::from_duration(Duration::from_secs(2)),
                    |_, _, state| {
                        if let Err(err) = portrait_fixture(state) {
                            state.backend.tty().abort_half(&err.to_string());
                        }
                        TimeoutAction::Drop
                    },
                )
                .map_err(|_| anyhow!("fixture timer unavailable"))?;
        }
        // Give the independent observer time for one DPU state snapshot.
        // No timer starts the experiment. This one can only restore native.
        niri.event_loop
            .insert_source(Timer::from_duration(hold), |_, _, state| {
                let tty = state.backend.tty();
                if tty.half.as_ref().is_none_or(|t| t.restore_queued.is_some()) {
                    return TimeoutAction::Drop;
                }
                if let Err(err) = tty.restore_half(&mut state.niri) {
                    tty.abort_half(&err.to_string());
                }
                TimeoutAction::Drop
            })
            .map_err(|_| anyhow!("restore timer unavailable"))?;
        Ok(false)
    }

    fn restore_half(&mut self, niri: &mut Niri) -> anyhow::Result<()> {
        let trial = self.half.as_ref().context("trial cancelled")?;
        let output = &trial.output;
        ensure!(
            trial.half_seq.is_some() && card_pid()? == trial.pid,
            "card changed"
        );
        check_scene(niri, output, trial.pid)?;
        let id = check_route(self, output)?;
        let state = niri
            .output_state
            .get_mut(output)
            .context("output removed")?;
        ensure!(
            matches!(state.redraw_state, RedrawState::Idle),
            "scene changed"
        );
        let trial = self.half.as_mut().unwrap();
        let comp = &mut self
            .devices
            .get_mut(&id.node)
            .unwrap()
            .surfaces
            .get_mut(&id.crtc)
            .unwrap()
            .compositor;
        let now = get_monotonic_time();
        ensure!(std::time::Instant::now() < trial.deadline, "late restore");
        info!("Y900_HALF_RESTORING");
        comp.y900_queue_native(
            &mut trial.ticket,
            (OutputPresentationFeedback::new(&trial.output), now),
        )?;
        trial.restore_queued = Some(now);
        state.redraw_state = wait_for_flip();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_packet_only() {
        assert!(valid_request(b"1920x1280"));
        for invalid in [
            b"".as_slice(),
            b"1920x1280\0",
            b"1920x1280\n",
            b"1920X1280",
            b"1920x128",
        ] {
            assert!(!valid_request(invalid));
        }
    }

    #[test]
    fn strict_card_pid() {
        assert_eq!(parse_pid(b"1234"), Some(1234));
        assert_eq!(parse_pid(b"1234\n"), Some(1234));
        for invalid in [
            "",
            "1",
            "0",
            "012",
            " 22",
            "22\n\n",
            "-2",
            "+2",
            "2147483648",
            "123\0",
        ] {
            assert_eq!(parse_pid(invalid.as_bytes()), None);
        }
    }

    #[test]
    fn deadline_and_sequence() {
        let q = Duration::from_secs(1);
        let at = q + Duration::from_millis(10);
        assert!(valid_completion(q, at, at, None, 42));
        assert!(valid_completion(q, at + BLANK, at, None, 42));
        assert!(!valid_completion(
            q,
            at + BLANK + Duration::from_nanos(1),
            at,
            None,
            42
        ));
        assert!(valid_completion(q, at, at, Some(42), 43));
        assert!(valid_completion(q, at, at, Some(u32::MAX), 0));
        assert!(!valid_completion(q, at, at, Some(42), 42));
        assert!(!valid_completion(q, at, at, Some(42), 41));
        assert!(!valid_completion(q, at, q + LIMIT, None, 42));
        assert!(!valid_completion(q, at, q, None, 42));
        assert!(!valid_completion(q, Duration::ZERO, at, None, 42));
        assert!(matches!(
            wait_for_flip(),
            RedrawState::WaitingForVBlank {
                redraw_needed: false,
                slot: FrameSlot::Closed
            }
        ));
    }
}
