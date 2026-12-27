//! Explicit, one-shot Y900 primary-plane probe. Never queues a frame.

use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{ensure, Context};
use smithay::backend::allocator::{Allocator, Buffer};
use smithay::backend::drm::compositor::y900_render_scratch;
use smithay::backend::drm::{DrmDeviceFd, PlaneConfig, PlaneState};
use smithay::backend::input::{InputEvent, KeyState, KeyboardKeyEvent, Keycode};
use smithay::backend::libinput::LibinputInputBackend;
use smithay::reexports::drm::control::{framebuffer, Device, FbCmd2Flags};

use super::{needs_dsi_handoff, Fourcc, Mode, Modifier, Rectangle, Transform, Tty, TtyOutputState};
use crate::niri::{LockRenderState, Niri, RedrawState, State};
use crate::render_helpers::renderer::AsGlesRenderer;
use crate::render_helpers::{RenderCtx, RenderTarget};

static ATTEMPTED: AtomicBool = AtomicBool::new(false);
const SCRATCH_TARGET: RenderTarget = RenderTarget::Screencast;

pub(super) fn on_input(event: &InputEvent<LibinputInputBackend>, state: &mut State) {
    let InputEvent::Keyboard { event } = event else {
        return;
    };
    // KEY_F11 (87) plus the evdev-to-XKB offset. Never consume the event.
    if event.key_code() != Keycode::new(87 + 8)
        || event.state() != KeyState::Pressed
        || state.niri.is_locking_or_locked()
        || !state.niri.monitors_active
        || state.niri.screenshot_ui.is_open()
        || ATTEMPTED.load(Ordering::Relaxed)
    {
        return;
    }
    let Some(keyboard) = state.niri.seat.get_keyboard() else {
        return;
    };
    let mods = keyboard.modifier_state();
    if !(mods.ctrl && mods.shift && mods.logo && !mods.alt)
        || std::env::var_os("NIRI_Y900_PRIVATE_PROBE").is_some()
        || std::env::var("NIRI_Y900_TEST_ONLY").as_deref() != Ok("1920x1280")
    {
        return;
    }
    let render = match std::env::var_os("NIRI_Y900_RENDER_SCRATCH") {
        None => false,
        Some(value) if value == "1" => true,
        Some(_) => return,
    };
    if let Some(tty) = state.backend.tty_checked() {
        match probe(tty, &state.niri, render) {
            Ok(()) => info!(
                "Y900 TEST_ONLY passed for 1920x1280 -> 3840x2560; rendered={render}; no flip"
            ),
            Err(err) => warn!("Y900 TEST_ONLY unavailable or failed: {err:#}"),
        }
    }
}

// This guard owns only the new, never-displayed FB. The caller keeps its BO
// alive until RMFB. Never retry an ambiguous RMFB against a possibly reused ID.
struct ScratchFb<'a> {
    fd: &'a DrmDeviceFd,
    handle: Option<framebuffer::Handle>,
}

impl ScratchFb<'_> {
    fn remove(&mut self) -> std::io::Result<()> {
        if let Some(handle) = self.handle.take() {
            self.fd.destroy_framebuffer(handle)?;
        }
        Ok(())
    }
}

impl Drop for ScratchFb<'_> {
    fn drop(&mut self) {
        if let Err(err) = self.remove() {
            warn!("Y900 scratch FB cleanup failed: {err}");
        }
    }
}

fn safe_kernel() -> bool {
    std::fs::read_to_string("/sys/module/msm/parameters/y900_test_only_safe")
        .is_ok_and(|value| value.trim() == "Y")
        && [
            ("y900_dfps", "N"),
            ("y900_dfps_fault", "N"),
            ("y900_dfps_switches", "0"),
        ]
        .into_iter()
        .all(|(name, expected)| {
            std::fs::read_to_string(format!("/sys/module/msm/parameters/{name}"))
                .is_ok_and(|value| value.trim() == expected)
        })
        && std::env::var_os("NIRI_Y900_DFPS").is_none()
        && std::env::var_os("NIRI_Y900_HALF_LAB").is_none()
}

fn scale_checks() -> anyhow::Result<u64> {
    std::fs::read_to_string("/sys/module/msm/parameters/y900_2x_checks")
        .context("kernel does not report Y900 scaler validation")?
        .trim()
        .parse()
        .context("invalid Y900 scaler validation counter")
}

pub(super) fn probe(tty: &mut Tty, niri: &Niri, render: bool) -> anyhow::Result<()> {
    ensure!(tty.is_active(), "session inactive");
    ensure!(safe_kernel(), "missing safe TEST_ONLY bandwidth accounting");
    scale_checks()?;
    #[cfg(feature = "y900-dfps")]
    ensure!(
        tty.dfps.is_none(),
        "use a session without the DFPS experiment"
    );
    ensure!(
        std::fs::read_to_string("/etc/tb522fu/board")?.trim() == "lenovo-tb522fu",
        "requires TB522FU"
    );
    let compatible = std::fs::read("/sys/firmware/devicetree/base/compatible")?;
    let mut outputs = tty.devices.iter().flat_map(|(node, dev)| {
        dev.surfaces
            .values()
            .map(move |surface| (node, dev, surface))
    });
    let (node, dev, surface) = outputs.next().context("no output")?;
    ensure!(outputs.next().is_none(), "more than one output");
    ensure!(
        needs_dsi_handoff(&compatible, &surface.name.connector),
        "requires the Y900 internal panel"
    );
    let compositor = &surface.compositor;
    let drm = compositor.surface();
    ensure!(
        !drm.is_legacy() && drm.is_active(),
        "requires active atomic KMS"
    );
    ensure!(!drm.commit_pending(), "pending KMS configuration");
    ensure!(
        drm.current_connectors().into_iter().eq([surface.connector]),
        "unexpected connector route"
    );
    let (live_fb, format) = compositor
        .idle_composited_primary()
        .context("need a settled frame with only the composited primary")?;
    ensure!(
        format.code == Fourcc::Argb8888 && format.modifier != Modifier::Invalid,
        "expected AR24 with explicit modifier"
    );
    let fd = drm.device_fd();
    let mode = drm.current_mode();
    ensure!(
        mode.size() == (3840, 2560)
            && mode.clock() == 1_434_576
            && mode.hsync() == (4000, 4052, 4180)
            && mode.vsync() == (2586, 2588, 2860)
            && mode.hskew() == 0
            && mode.vscan() == 0
            && mode.flags().is_empty()
            && mode.vrefresh() == 120
            && fd.get_crtc(drm.crtc())?.mode() == Some(mode),
        "requires the existing native 120 Hz mode"
    );
    ensure!(
        dev.allocator.as_fd().as_raw_fd() == fd.as_raw_fd(),
        "allocator does not share the KMS file description"
    );
    let mut found = false;
    for handle in fd.plane_handles()? {
        let plane = fd.get_plane(handle)?;
        if plane.crtc() == Some(drm.crtc()) {
            ensure!(
                handle == drm.plane() && plane.framebuffer() == Some(live_fb),
                "unexpected active plane or stale primary"
            );
            found = true;
        }
    }
    ensure!(found, "primary not active");
    ensure!(niri.output_state.len() == 1, "expected one mapped output");
    let (output, state) = niri.output_state.iter().next().context("missing output")?;
    let id = output
        .user_data()
        .get::<TtyOutputState>()
        .context("missing KMS route")?;
    ensure!(
        id.node == *node
            && id.crtc == drm.crtc()
            && output.current_mode() == Some(Mode::from(mode))
            && matches!(state.lock_render_state, LockRenderState::Unlocked)
            && state.lock_surface.is_none(),
        "output mismatch or lock handoff"
    );
    if render {
        ensure!(
            dev.render_node == Some(tty.primary_render_node)
                && (output.current_transform() == Transform::Normal
                    || (output.current_transform() == Transform::_90
                        && std::env::var("NIRI_Y900_PORTRAIT").as_deref() == Ok("90")
                        && std::env::var_os("NIRI_Y900_PRIVATE_PROBE").is_some()))
                && matches!(state.redraw_state, RedrawState::Idle)
                && !state.unfinished_animations_remain
                && !state.hdr_scanout_active
                && !surface.ipc_color_pending
                && surface.last_blend == Some(None),
            "scratch render requires idle, supported orientation, single-GPU SDR"
        );
    }
    ensure!(
        !ATTEMPTED.swap(true, Ordering::Relaxed),
        "already attempted"
    );

    // Clone the existing allocator only. Do not resize or acquire a swapchain slot.
    let mut allocator = dev.allocator.clone();
    let bo = allocator.create_buffer(1920, 1280, format.code, &[format.modifier])?;
    ensure!(
        bo.width() == 1920 && bo.height() == 1280 && bo.format() == format,
        "allocator changed size or modifier"
    );
    if render {
        // Use a new filtered scene on the primary GPU. Screencast masks both
        // kinds of blocked windows. No pointer/DnD, live framebuffer copy,
        // pixel mapping, readback or presentation feedback.
        let mut gpu = tty
            .gpu_manager
            .single_renderer(&tty.primary_render_node)
            .context("primary renderer unavailable")?;
        let renderer = gpu.as_gles_renderer();
        let elements = niri.render_to_vec(
            RenderCtx {
                renderer,
                target: SCRATCH_TARGET,
                xray: None,
            },
            output,
            false,
        );
        ensure!(!elements.is_empty(), "empty scratch scene");
        y900_render_scratch(
            renderer,
            &bo,
            output.current_scale().fractional_scale(),
            output.current_transform(),
            &elements,
        )
        .context("scratch composition failed")?;
    }
    // Recheck the active primary after the optional blocking GPU work.
    ensure!(
        safe_kernel()
            && drm.is_active()
            && !drm.commit_pending()
            && fd.get_crtc(drm.crtc())?.mode() == Some(mode)
            && fd.get_plane(drm.plane())?.framebuffer() == Some(live_fb),
        "TEST_ONLY guard or display state changed"
    );
    // Avoid the exporter's legacy ADDFB fallback. No pixels are mapped or read.
    let handle = fd.add_planar_framebuffer(&bo, FbCmd2Flags::MODIFIERS)?;
    let mut scratch = ScratchFb {
        fd,
        handle: Some(handle),
    };
    let candidate = PlaneState {
        handle: drm.plane(),
        config: Some(PlaneConfig {
            src: Rectangle::from_size(bo.size()).to_f64(),
            dst: Rectangle::from_size((3840, 2560).into()),
            transform: Transform::Normal,
            alpha: 1.0,
            damage_clips: None,
            fb: handle,
            fence: None,
        }),
    };
    info!("Y900 testing one primary plane with {format:?}");
    // The counter covers validation, including attempts rejected later. It
    // only identifies this candidate in the exclusive, single-output session.
    let before = scale_checks()?;
    let tested = drm.test_state([candidate], false);
    let after = scale_checks();
    scratch.remove().context("scratch RMFB failed")?;
    tested.context("atomic TEST_ONLY rejected")?;
    ensure!(after? > before, "no matching VIG scale cost calculation");
    ensure!(
        fd.get_crtc(drm.crtc())?.mode() == Some(mode)
            && fd.get_plane(drm.plane())?.framebuffer() == Some(live_fb),
        "display state changed during TEST_ONLY"
    );
    Ok(())
}

#[test]
fn scratch_obeys_both_capture_restrictions() {
    use niri_config::{BlockOutFrom, BlockOutKind, BlockOutTarget};

    for target in [BlockOutTarget::Screencast, BlockOutTarget::ScreenCapture] {
        for kind in [BlockOutKind::Fill, BlockOutKind::Hide] {
            let rule = Some(BlockOutFrom { target, kind });
            assert!(SCRATCH_TARGET.should_block_out(rule));
            assert_eq!(SCRATCH_TARGET.should_hide(rule), kind == BlockOutKind::Hide);
        }
    }
}
