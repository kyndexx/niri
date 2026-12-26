//! Explicit, one-shot Y900 primary-plane probe. Never queues a frame.

use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{ensure, Context};
use smithay::backend::allocator::{Allocator, Buffer};
use smithay::backend::drm::{DrmDeviceFd, PlaneConfig, PlaneState};
use smithay::backend::input::{InputEvent, KeyState, KeyboardKeyEvent, Keycode};
use smithay::backend::libinput::LibinputInputBackend;
use smithay::reexports::drm::control::{framebuffer, Device, FbCmd2Flags};

use super::{needs_dsi_handoff, Fourcc, Modifier, Rectangle, Transform, Tty};
use crate::niri::State;

static ATTEMPTED: AtomicBool = AtomicBool::new(false);

pub(super) fn on_input(event: &InputEvent<LibinputInputBackend>, state: &mut State) {
    let InputEvent::Keyboard { event } = event else {
        return;
    };
    // KEY_F11 (87) plus the evdev-to-XKB offset. Never consume the event.
    if event.key_code() != Keycode::new(87 + 8)
        || event.state() != KeyState::Pressed
        || state.niri.is_locking_or_locked()
        || !state.niri.monitors_active
        || ATTEMPTED.load(Ordering::Relaxed)
    {
        return;
    }
    let Some(keyboard) = state.niri.seat.get_keyboard() else {
        return;
    };
    let mods = keyboard.modifier_state();
    if !(mods.ctrl && mods.shift && mods.logo && !mods.alt)
        || std::env::var("NIRI_Y900_TEST_ONLY").as_deref() != Ok("1920x1280")
    {
        return;
    }
    if let Some(tty) = state.backend.tty_checked() {
        match probe(tty) {
            Ok(()) => info!("Y900 TEST_ONLY passed for 1920x1280 -> 3840x2560; no flip"),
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

fn probe(tty: &Tty) -> anyhow::Result<()> {
    ensure!(tty.is_active(), "session inactive");
    let compatible = std::fs::read("/sys/firmware/devicetree/base/compatible")?;
    let mut outputs = tty
        .devices
        .values()
        .flat_map(|dev| dev.surfaces.values().map(move |surface| (dev, surface)));
    let (dev, surface) = outputs.next().context("no output")?;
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
            && mode.hsync().2 == 4180
            && mode.vsync().2 == 2860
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
    let tested = drm.test_state([candidate], false);
    scratch.remove().context("scratch RMFB failed")?;
    tested.context("atomic TEST_ONLY rejected")?;
    Ok(())
}
