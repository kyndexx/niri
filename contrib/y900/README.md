# Y900 discrete refresh and DPU scaling experiments

All Y900 features are off by default. Keep the packaged session and the user's
saved VRR preference intact. Use separate, coordinated
[temporary graphical sessions](lab/README.md) for hardware trials.

- `y900-dfps` requests two discrete native timings, 60 Hz at rest and 120 Hz
  during interaction or motion. See [policy and recovery](#experimental-discrete-refresh-policy).
- `y900-render` includes `y900-dfps` and adds an independent, session-only
  [render target](#session-rendering-resolution) for the fixed 120 Hz mode.
- `y900-test-only` checks a 1920×1280 AR24 framebuffer on the 3840×2560
  primary plane. It never presents that buffer or changes desktop rendering.
- `y900-half-lab` permits one isolated primary flip and return after a separate
  successful probe. The desktop continues to use its native rendering size.

## Build in a disposable Linux copy

Use neighboring copies of the niri and Smithay `y900/display-probe` trees.
The tested niri base is `cc1c407a2e` with this series. Smithay `fd591eb`
includes the guarded atomic transaction, manual mode tickets, VT handoff
and a primary-only swapchain on top of `9d669a11`. Keep dependency and target caches inside
the project. Use a complete Linux checkout for each tree.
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
cargo check -p niri --features y900-dfps,y900-test-only,y900-half-lab
cargo check --locked -p niri
LIBGL_ALWAYS_SOFTWARE=1 EGL_PLATFORM=surfaceless cargo test --locked -p niri \
  --lib --features y900-dfps,y900-test-only,y900-half-lab y900 -- --test-threads=1
cargo test --locked -p niri-ipc --lib
cargo build --locked -p niri --bin niri --features y900-dfps,y900-test-only,y900-half-lab
# Separate desktop build, without the test trigger or one-shot lab flip.
cargo test --locked -p niri-ipc --features clap --lib y900
cargo test --locked -p niri --features y900-render --lib backend::tty::y900_render
cargo build --release --locked -p niri --bin niri --features y900-render
```

Keep the checked-in lockfile and source URLs unchanged in the maintenance
checkout. A local path override changes the resolution in the disposable copy.
The optional `y900-lab-fixture` adds a fixed synthetic touch on the isolated
portrait test card only. Include it in a separate test build and leave it
out of normal builds. The [lab procedure](lab/README.md) distinguishes
synthetic from physical touch.
The static tests detect common regressions in call order and flags. They do
not validate the kernel, GPU or allocation. The headless EGL test uses
two synthetic outputs, fractional scaling, hit testing and protected windows.
Its second GLES pass models enlargement. It cannot exercise a DPU scaler.
For a full run remove the `y900` filter. Use a private `XDG_RUNTIME_DIR`
and surfaceless Mesa with a software renderer on a development host.

## Experimental run boundary

This is an offline development path, disabled by default. No deployment on
the current tablet is required. A future isolated hardware experiment needs
separate approval. Both variants require the TB522FU board ID and a kernel
that reports `Y` in `/sys/module/msm/parameters/y900_test_only_safe`. Missing
or unexpected values stop the probe before allocation. The experimental
kernel must also expose the read-only `y900_2x_checks` counter. Leave
`NIRI_Y900_DFPS` unset. A loaded DFPS driver rejects this probe.

A test session must be explicitly selected and started with the feature and
`NIRI_Y900_TEST_ONLY=1920x1280`. Use the internal panel alone at its existing
native 120 Hz mode. Allow the frame queue to settle. The deliberate trigger
is **Ctrl+Shift+Super+F11** while unlocked. Key events still reach normal
bindings. Avoid binding the same chord to other commands.

Leaving `NIRI_Y900_RENDER_SCRATCH` unset selects the original geometry-only
test. Set it to `1` in addition to the first variable to recompose a full
frame into the same 1920×1280 BO later used in the atomic check. Any other
value cancels the probe. The renderer uses the original fractional scale
and halves element geometry once. It uses niri's screencast filtering for
both kinds of protected content and excludes the cursor and drag icon.
Use a non-sensitive test scene. The probe has no pixel readback or image
output. GPU completion, full damage and a visible element are required
before registering the scratch framebuffer.

The guard rejects lock handoff, the screenshot UI, legacy KMS, active
cursor/overlay planes, pending changes, unexpected geometry, framebuffer
identity, modifier and differing device descriptors. Composition additionally
requires idle SDR on the primary GPU. Only the private portrait probe
permits a 90° transform. The keyboard probe requires normal orientation.
The kernel flag and primary
are checked again after rendering. A precondition failure before allocation
does not consume the single attempt.
Once allocation starts there is no retry within this compositor process.
Check the session log for the result. No desktop configuration is written.
To leave the experiment use the original binary and normal session environment.

The call is `test_state([candidate], false)`. This requests atomic
`TEST_ONLY` without `ALLOW_MODESET`. A temporary GEM buffer and framebuffer
are created. The latter is removed after the call. Success requires the
kernel to accept the candidate, the VIG cost counter to advance, and the
live mode and framebuffer to match the original. A counter increment alone
can also occur on a later rejection. The check describes the proposed
assignment, with no evidence of a displayed frame, quality or energy.
The kernel gate addresses bandwidth accounting in `dpu_crtc_atomic_check`.
Do not loop this probe, run it in a live user session or use it as a power
benchmark. The scratch variant spends GPU time on one additional frame.

## Session rendering resolution

Use a matched desktop build with DMS `dbed226` or a compatible later revision.
Pass `NIRI_Y900_DFPS=1` to the actual niri process at launch. The KDL environment
section only affects children. Leave all lab variables unset. The session starts
at native size and never writes a rendering choice to KDL. The internal display
must be the only active output, unlocked, in SDR at fixed 120 Hz with automatic
refresh off. The driver must support safe atomic tests and the 2× VIG counter.
Keep explicit high-depth settings intact. The path needs an AR24 swapchain
with an explicit modifier and no output LUT.

Read `niri msg -j outputs` before and after each request. On DSI-1,
`y900_render.available` allows entry. The command acknowledges the request.
Wait for `pending=false`, `fault=false` and the requested `half` value
after presentation. The scanout mode stays at 3840 × 2560.

```sh
niri msg output DSI-1 render-resolution 1920x1280
niri msg -j outputs
# Restore native rendering before changing panel timings, colors or power.
niri msg output DSI-1 render-resolution 3840x2560
niri msg -j outputs
```

The compositor first obtains one native composited primary if necessary.
Direct scanout, hardware cursor, overlays and render-ahead stay off during
scaling. Each frame uses a full redraw with the existing logical scale and
transform. Smithay tests the primary before page flip. At the transition
niri checks the presented framebuffer, source and destination against KMS.
Locking, blanking, changing VT or enabling another display cancels the
request. An incompatible configuration reload waits for native restoration.
The IPC rejects incompatible explicit panel changes while scaling.
An error latches `fault` and requests native rendering with one bounded
retry. Check the active primary independently after failure. Recovery
remains available through the native command. A fresh login starts native.

### Hardware acceptance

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

## Experimental discrete refresh policy

The separate `y900-dfps` feature requires explicit `NIRI_Y900_DFPS=1` at startup,
the TB522FU board and device-tree identities, and the read-only kernel parameter
`/sys/module/msm/parameters/y900_dfps` set to `Y`. The companion read-only
parameter `y900_dfps_fault` must read `N` at startup and immediately before
and after every automatic commit. The driver must advance the read-only
`y900_dfps_switches` counter exactly once for a successful ioctl, and
leave it unchanged on rejection. Keep the one-shot scaling probe separate
from the desktop build. Hardware qualification still requires independent timing measurements
and observation of the panel, including visible flashes or dropped frames.

On the single active DSI-1 panel, `variable-refresh-rate` enables discrete
3840×2560 switching. Touch, scrolling and gestures request 120 Hz immediately.
Two non-cursor scene updates changing at least 2.5% each within 100 ms also
request 120 Hz. The last such event starts a three-second hold before 60 Hz.
Damage is a heuristic. A client repainting an unchanged large surface can keep
the high rate active, and small videos may fall below threshold. Switching waits
for presentation, pauses during lock, blanking, session suspension and multiple
outputs, and never requests a modeset on automatic failure. If entry from
another rate was blocked, explicitly disable and re-enable on the unlocked
panel alone. Unlocking or disconnecting an external output cannot replay
the blocked modeset.

On VT resume, an opted-in panel can inherit the exact opposite timing from
an active single-connector DSI-1 route. This preserves the saved fixed
choice without replaying a stale transient mode on the first frame. It
requires the pair to be advertised, hardware VRR off and no explicit
pending modeset or restoration. The first presentation and safety checks
still precede a new automatic transition. A disabled output, changed
route or unrecognized timing uses ordinary session recovery. Check VT
handoff separately from the two live timing transitions.

In `niri msg --json outputs`, read `y900_dfps.enabled` for the accepted setting,
`manual_millihz` for the fixed setting, `pending` for an unfinished request
or initial frame, and `fault` for a latched stop. Keep the
fixed mode in configuration. The `current_mode` index reflects the DRM mode.
A successful ioctl can still coincide with a late hardware failure. If the
fault parameter disappears or differs from `N`, the physical refresh rate is
unknown even when the DRM mode has changed. The policy stops and keeps
`fault` set even after an explicit Off in that session.

Use `niri msg output DSI-1 vrr off` to request the configured fixed rate.
Healthy 60 ↔ 120 Hz changes, including restoration on Off, wait for the
next settled frame boundary and use the same atomic request without
`ALLOW_MODESET`. Input cannot override an outstanding restoration. During
that wait IPC retains the previous accepted settings. A blocked queue gets
at most one redraw and a 750 ms deadline. A busy result requires an actual
presentation before retry. A rejected live commit has no modeset fallback.
Rejection of either a queued restoration or a normal mode request latches
`fault` and preserves the previous settings. Reloading the same request
cannot retry it. Recreating DSI-1 on the same device retains the failed
selection for this process. Select a different fixed rate for manual recovery.

If the DRM mode already matches the desired rate after a hardware fault,
Off alone cannot establish hardware recovery. In an authorized test, select
a different supported fixed rate, then select the desired rate and verify
actual scanout. No automatic recovery cycle runs. Entering or leaving the
pair from 30, 90 or 144 Hz can cause a normal modeset and visible blink.
The discrete panel keeps the hardware VRR bit off. An on-demand preference
alone does not activate the policy. External displays retain their original
behavior. Use the existing DMS row with the matching shell after panel
qualification. While multiple outputs are
active, DMS protects the internal rate and switch from changes and keeps
external controls available. At the next approved session
start, restore the packaged binary, original settings and environment.
