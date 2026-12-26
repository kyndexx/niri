# Y900 DPU scaling feasibility probe

The optional `y900-test-only` feature checks whether the live atomic KMS backend
would accept an AR24 1920×1280 source on the 3840×2560 primary plane. It does
not display the scratch framebuffer, lower the desktop render size or measure
power. The normal build has no probe input handler.

## Build in a disposable Linux copy

Use the Y900 niri base `cc1c407a2e` with this change and the adjacent Smithay
checkout based on `9d669a11` with commit `e3b1d14` on `y900/display-probe`.
From the unmodified niri manifest in that copy, change the two workspace
dependency sources to their local paths. Leave other features intact.

```sh
python3 -IB contrib/y900/test_probe.py
python3 - <<'PY'
from pathlib import Path
p = Path("Cargo.toml")
data = p.read_text()
ref = 'git = "https://github.com/KIDult2226/smithay.git"\nrev = "9d669a11d4850b741a3a77e7f8e634791b9503b5"'
assert data.count(ref) == 2
data = data.replace(ref, 'path = "../smithay"', 1)
p.write_text(data.replace(ref, 'path = "../smithay/smithay-drm-extras"', 1))
PY
cargo check -p niri --features y900-test-only
cargo check -p niri
cargo test -p niri --lib --features y900-test-only backend::tty::tests
```

Keep the checked-in lockfile and source URLs unchanged in the maintenance
checkout. A local path override changes the resolution in the disposable copy.
The static tests detect common regressions in call order and flags. They do
not validate the kernel, GPU or allocation.

## Experimental run boundary

A test session must be explicitly selected and started with the feature and
`NIRI_Y900_TEST_ONLY=1920x1280`. Use the internal panel alone at its existing
native 120 Hz mode. Allow the frame queue to settle. The deliberate trigger
is **Ctrl+Shift+Super+F11** while unlocked. Key events still reach normal
bindings. Avoid binding the same chord to other commands.

The guard rejects legacy KMS, active cursor/overlay planes, pending changes,
unexpected geometry, framebuffer identity, modifier and differing device
descriptors. A precondition failure does not consume the single attempt.
Once allocation starts there is no retry within this compositor process.
Check the session log for the result. No desktop configuration is written.
To leave the experiment use the original binary and normal session environment.

The call is `test_state([candidate], false)`. This requests atomic
`TEST_ONLY` without `ALLOW_MODESET`. A temporary GEM buffer and framebuffer
are created. The latter is removed after the call. A successful return proves
only that this combination passed the kernel's check at that instant.
It says nothing about visual quality, actual scaler assignment or energy.
The Y900 kernel's `dpu_crtc_atomic_check` also changes bandwidth accounting.
Inspect that behavior before a board test. Do not loop the probe, use it as
a benchmark, run it in a live user session or assume the real display is
unaffected by every driver-side check.

## Planned Y900 display controls

Keep native **3840 × 2560** rendering as the default. Lower rendering resolution
is opt-in. After validating the path, reuse the desktop-resolution row as
a rendering-resolution selector with two options, native and 1920 × 1280.
Keep the separate workspace scale row intact. Do not add a second toggle.
Seamless refresh work takes priority.

Before exposing the selector, verify a real 1920 × 1280 composition target
and 2× DPU enlargement to native scanout in an isolated session. Observe the
assigned planes, source and destination rectangles, orientation, fractional
desktop scale, cursor, touch mapping, overlays, screen capture and wake after
a normal screen blank. Compare legibility, delivered frames and whole-system
power at the same output rate, brightness and workload. An atomic check or
an offscreen benchmark alone cannot qualify the feature.

Only offer the control on a validated internal-panel path. Keep the current
logical workspace and refresh preference. Choosing native must immediately
restore 3840 × 2560 rendering. On allocation or commit failure, an unsupported
layout or a compositor restart, fall back to native and keep the user's
saved monitor mode intact. Verify both directions before release.

On this internal panel only, the future refresh policy will reuse the existing
variable-refresh control. On means a discrete 60 Hz idle mode and 120 Hz during
touch, scrolling or sustained motion. Off restores the most recent manual
fixed rate, which may be neither 60 nor 120. Persist manual choices separately
from transient mode notifications. Never treat a temporary rate as a manual
choice, including during restart or recovery. Preserve external-display VRR
semantics. The policy is gated on validated seamless switching and must be
identified as discrete mode changes in the UI. No policy runs in this probe.
