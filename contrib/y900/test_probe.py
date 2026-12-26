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
    )
    require(not re.search(r"\b(" + "|".join(forbidden) + r")\s*\(", text),
            "unexpected display, master, legacy or rendering call")
    require(text.count(".test_state(") == 1, "expected exactly one test")
    require(text.count("destroy_framebuffer(") == 1, "ambiguous removal")
    require(text.count("add_planar_framebuffer(") == 1, "ambiguous FB creation")
    pos = 0
    for token in (
        "event.key_code()", "KeyState::Pressed", "is_locking_or_locked()",
        "mods.ctrl && mods.shift && mods.logo && !mods.alt",
        'std::env::var("NIRI_Y900_TEST_ONLY")', 'Ok("1920x1280")',
        "tty_checked()", "tty.is_active()", "needs_dsi_handoff(", "!drm.is_legacy()",
        "!drm.commit_pending()", "idle_composited_primary()", "Fourcc::Argb8888",
        "format.modifier != Modifier::Invalid", "mode.size() == (3840, 2560)",
        "fd.get_crtc(drm.crtc())?.mode() == Some(mode)",
        "dev.allocator.as_fd().as_raw_fd() == fd.as_raw_fd()",
        "plane.framebuffer() == Some(live_fb)", "ATTEMPTED.swap(true,",
        "allocator.create_buffer(1920, 1280, format.code, &[format.modifier])?",
        "bo.format() == format", "fd.add_planar_framebuffer(&bo, FbCmd2Flags::MODIFIERS)?",
        "let mut scratch = ScratchFb", "src: Rectangle::from_size(bo.size()).to_f64()",
        "dst: Rectangle::from_size((3840, 2560).into())", "fb: handle,",
        "let tested = drm.test_state([candidate], false);", "scratch.remove().context(",
        "tested.context(",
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

    def test_detects_bad_variants(self):
        for old, new in (
            ("[candidate], false", "[candidate], true"),
            ("!drm.is_legacy()", "true"),
            ("self.handle.take()", "self.handle"),
            ("scratch.remove()", "Ok(())"),
            ("info!(\"Y900 testing", "drm.page_flip(); info!(\"Y900 testing"),
            ("set_placeholder", "add_framebuffer()"),
        ):
            changed = self.probe.replace(old, new) if old in self.probe else self.probe + new
            with self.subTest(token=old), self.assertRaises(ValueError):
                verify_source(changed)


if __name__ == "__main__":
    unittest.main()
