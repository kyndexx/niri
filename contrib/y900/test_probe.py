"""Static regression checks for the pinned niri and adjacent Smithay checkouts."""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[3]
SM = "src/backend/drm/compositor/mod.rs"
TTY = "src/backend/tty.rs"
PROBE = "src/backend/tty/y900_probe.rs"
PIN = "9d669a11d4850b741a3a77e7f8e634791b9503b5"


def verify_source(text):
    def require(condition, msg):
        if not condition:
            raise ValueError(msg)

    forbidden = (
        "atomic_commit", "set_crtc", "set_plane", "set_mode", "use_mode",
        "commit", "commit_frame", "queue_frame", "page_flip", "set_master",
        "acquire_master_lock", "open", "add_framebuffer", "destroy_dumb_buffer",
        "claim_plane", "reset_buffers", "render_frame", "set_connectors",
        "copy_framebuffer", "map_texture", "copy_texture", "write", "save",
        "change_current_state", "set_preferred", "use_vrr", "queue_redraw",
    )
    require(not re.search(r"\b(" + "|".join(forbidden) + r")\s*\(", text),
            "unexpected display, master, legacy or rendering call")
    require(text.count(".test_state(") == 1, "expected exactly one test")
    require(text.count("destroy_framebuffer(") == 1, "ambiguous removal")
    require(text.count("add_planar_framebuffer(") == 1, "ambiguous FB creation")
    require(text.count("y900_render_scratch(") == 1, "expected exactly one renderer call")
    require(text.count("safe_kernel()") == 3, "check before allocation and after GPU work")
    require("RenderTarget::Output" not in text, "unfiltered target")
    require("const SCRATCH_TARGET: RenderTarget = RenderTarget::Screencast;" in text,
            "both capture restrictions must apply")
    pos = 0
    for token in (
        "event.key_code()", "KeyState::Pressed", "is_locking_or_locked()",
        "!state.niri.monitors_active", "state.niri.screenshot_ui.is_open()",
        "mods.ctrl && mods.shift && mods.logo && !mods.alt",
        'std::env::var("NIRI_Y900_TEST_ONLY")', 'Ok("1920x1280")',
        'std::env::var_os("NIRI_Y900_RENDER_SCRATCH")', "None => false,",
        'Some(value) if value == "1" => true,', "Some(_) => return,",
        "tty_checked()", '"/sys/module/msm/parameters/y900_test_only_safe"',
        'value.trim() == "Y"', '("y900_dfps", "N")', '("y900_dfps_fault", "N")',
        '("y900_dfps_switches", "0")', 'var_os("NIRI_Y900_DFPS").is_none()',
        'var_os("NIRI_Y900_HALF_LAB").is_none()', '"/sys/module/msm/parameters/y900_2x_checks"',
        "tty.is_active()", "ensure!(safe_kernel()", "scale_checks()?;",
        "tty.dfps.is_none()", '"lenovo-tb522fu"', "needs_dsi_handoff(", "!drm.is_legacy()",
        "!drm.commit_pending()", "idle_composited_primary()", "Fourcc::Argb8888",
        "format.modifier != Modifier::Invalid", "mode.size() == (3840, 2560)",
        "fd.get_crtc(drm.crtc())?.mode() == Some(mode)",
        "dev.allocator.as_fd().as_raw_fd() == fd.as_raw_fd()",
        "plane.framebuffer() == Some(live_fb)", "niri.output_state.len() == 1",
        "id.node == *node", "id.crtc == drm.crtc()", "LockRenderState::Unlocked",
        "state.lock_surface.is_none()", "if render {", "dev.render_node == Some(tty.primary_render_node)",
        "output.current_transform() == Transform::Normal", "RedrawState::Idle",
        "!state.hdr_scanout_active", "ATTEMPTED.swap(true,",
        "allocator.create_buffer(1920, 1280, format.code, &[format.modifier])?",
        "bo.format() == format", "if render {", "let elements = niri.render_to_vec(",
        "target: SCRATCH_TARGET,", "output,\n            false,", "!elements.is_empty()",
        "y900_render_scratch(", "renderer,", "&bo,", "output.current_scale().fractional_scale(),",
        "output.current_transform(),", "&elements,", '.context("scratch composition failed")?;',
        "safe_kernel()", "!drm.commit_pending()", "fd.get_plane(drm.plane())?.framebuffer() == Some(live_fb)",
        "fd.add_planar_framebuffer(&bo, FbCmd2Flags::MODIFIERS)?",
        "let mut scratch = ScratchFb", "src: Rectangle::from_size(bo.size()).to_f64()",
        "dst: Rectangle::from_size((3840, 2560).into())", "fb: handle,",
        "let before = scale_checks()?;", "let tested = drm.test_state([candidate], false);",
        "let after = scale_checks();", "scratch.remove().context(", "tested.context(",
        "after? > before", "fd.get_crtc(drm.crtc())?.mode() == Some(mode)",
        "fd.get_plane(drm.plane())?.framebuffer() == Some(live_fb)",
    ):
        pos = text.index(token, pos) + len(token)
    require("impl Drop for ScratchFb" in text and "self.handle.take()" in text,
            "guard missing")


class Contract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.stage = ROOT
        cls.probe = (cls.stage / "niri" / PROBE).read_text(encoding="utf-8")

    def test_pins_and_feature(self):
        cargo = (self.stage / "niri/Cargo.toml").read_text(encoding="utf-8")
        self.assertEqual(cargo.count('rev = "' + PIN + '"'), 2)
        self.assertIn('y900-half-lab = []', cargo)
        self.assertIn('[features]\ny900-test-only = []\ndefault = ["dbus", "systemd", "xdp-gnome-screencast"]', cargo)
        tty = (self.stage / "niri" / TTY).read_text(encoding="utf-8")
        self.assertEqual(tty.count('#[cfg(feature = "y900-test-only")]'), 2)
        self.assertEqual(tty.count("y900_probe::on_input("), 1)
        self.assertIn("y900_probe::on_input(&event, state);\n                state.process_libinput_event", tty)

    def test_smithay_reader(self):
        src = (self.stage / "smithay" / SM).read_text(encoding="utf-8")
        body = src.split("pub fn idle_composited_primary(&self)")[1].split("    /// Returns a reference")[0]
        for token in ("reset_pending", "pending_frame", "queued_frame", "next_frame",
                      "current_frame", "*handle != primary", "ScanoutBuffer::Swapchain"):
            self.assertIn(token, body)
        self.assertNotIn("&mut", body)

    def test_flags_at_pinned_revision(self):
        base = ROOT / "smithay/src/backend/drm/surface"
        dispatch = (base / "mod.rs").read_text(encoding="utf-8")
        self.assertIn("DrmSurfaceInternal::Atomic(surf) => surf.test_state(planes, allow_modeset)", dispatch)
        atomic = (base / "atomic.rs").read_text(encoding="utf-8")
        self.assertRegex(atomic, r"else \{\s*AtomicCommitFlags::TEST_ONLY\s*\};\s*self.fd.atomic_commit\(flags, req.build\(\)\?\)")
        self.assertIn("self.test_state_internal(planes, allow_modeset, &current, &pending)", atomic)

    def test_candidate_and_cleanup(self):
        verify_source(self.probe)

    def test_policy_only_changes_invalidate_copied_profiles(self):
        management = (ROOT / "niri/src/protocols/output_management.rs").read_text(encoding="utf-8")
        self.assertIn("old.y900_dfps != conf.y900_dfps", management)
        self.assertIn("self.current_config.find(&name) != new_config.find(&name)", management)
        self.assertEqual(management.count("self.invalidate_configurations()"), 2)
        self.assertIn("current_config.current_mode == Some(index)", management)
        self.assertIn("output.y900_dfps.is_some() && output.vrr_enabled == vrr.is_some()", management)

    def test_half_trial_is_separate_and_bounded(self):
        half = (ROOT / "niri/src/backend/tty/y900_half.rs").read_text(encoding="utf-8")
        backend = (ROOT / "smithay/src/backend/drm/compositor/y900_half.rs").read_text(encoding="utf-8")
        for src, tokens in [
            (half, ['"NIRI_Y900_DFPS"', '"NIRI_Y900_TEST_ONLY"', '"NIRI_Y900_RENDER_SCRATCH"',
                    "half_lab_clients == 1", "Timer::from_deadline(deadline)", "y900_queue_half(",
                    "submitted == expected", "at >= queued", "std::time::Instant::now() < trial.deadline",
                    "comp.y900_verify_half(", "Duration::from_millis(120)", "comp.y900_hold_static(",
                    "Y900_HALF_PRESENTED", "Timer::from_duration(hold)",
                    "Y900_HALF_RESTORING", "comp.y900_queue_native(", "trial.restore_queued = Some(now)"]),
            (backend, ["self.y900_check_frame(old,", ".test_state(&self.surface, false,",
                       "checked_candidate(half,", "self.y900_check_frame(old,", "ticket.deadline",
                       ".page_flip(&self.surface, false, true, true)", "self.pending_frame = Some("]),
        ]:
            pos = 0
            for token in tokens:
                pos = src.index(token, pos) + len(token)
        self.assertNotIn(".commit(", backend)
        self.assertNotIn("y900_queue_half", self.probe)

    def test_detects_bad_variants(self):
        for old, new in (
            ("[candidate], false", "[candidate], true"),
            ('value.trim() == "Y"', "true"),
            ('("y900_dfps", "N")', '("y900_dfps", "Y")'),
            ('var_os("NIRI_Y900_HALF_LAB").is_none()', "true"),
            ("None => false,", "None => true,"),
            ("RenderTarget::Screencast", "RenderTarget::ScreenCapture"),
            ("target: SCRATCH_TARGET,", "target: RenderTarget::Output,"),
            ("&bo,", "&different_bo,"),
            ("!state.hdr_scanout_active", "true"),
            ("LockRenderState::Unlocked", "LockRenderState::Locked"),
            ("readback_placeholder", "renderer.map_texture()"),
            ("write_placeholder", "std::fs::write()"),
            ("!drm.is_legacy()", "true"),
            ("self.handle.take()", "self.handle"),
            ("scratch.remove()", "Ok(())"),
            ("after? > before", "true"),
            ("let after = scale_checks();", "let after = Ok(100);"),
            ("info!(\"Y900 testing", "drm.page_flip(); info!(\"Y900 testing"),
            ("set_placeholder", "add_framebuffer()"),
        ):
            changed = self.probe.replace(old, new) if old in self.probe else self.probe + new
            with self.subTest(token=old), self.assertRaises(ValueError):
                verify_source(changed)


if __name__ == "__main__":
    unittest.main()
