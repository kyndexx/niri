# Temporary Y900 display sessions

These files run a **single supervised graphical trial**. Keep the installed
session, its fixed rate and the user's VRR setting unchanged. Do not use
the lab on a multi-user, locked or busy seat. Obtain permission for the
screen interruption and separately for each required reboot.

## Prepare and check

1. Build the paired niri and Smithay commits as described [above](../README.md).
   Verify the expected ARM64 binary digest independently. Use the controller
   and matching display module from the Linux maintenance tree.
2. Stage `niri`, `guard.py`, `seat.py`, `bench.kdl`, `LabCard.qml` and Linux
   `y900/display/watch_dfps.py`, `y900/display/scale_route.py` and
   `y900/display/power/refresh_power.py`
   in a new root-owned `/run/y900-display-niri`.
   Include the reviewed read-only `check_console.py` from
   `y900-porting/packages/tb522fu-usb-getty/` (USB-getty fix `9064ab5`).
   Check the staged sources and data against trusted local digests.
   Give only the executable and directory mode 0755. Use 0644 for source
   and configuration. Keep the directory and all files free of symlinks.
3. Run `./niri validate -c bench.kdl` and
   `/usr/lib/qt6/bin/qmllint LabCard.qml` as the desktop user. Verify the
   original single internal panel is active at 3840×2560, 120 Hz and
   scale 2.5. Keep an independent, authenticated recovery channel open.
4. Use the privileged read-only preflight below. The active local session
   must be under greetd on VT1. VT8 must be vacant. The guard checks the
   session and its process again before returning. A preflight alone never
   changes VT or launches the test.

```sh
cd /run/y900-display-niri
sudo python3 -IBS ./guard.py rehearse --user "$USER"
```

Do not use `StandardInput=tty`, `tty-fail` or `TTYReset=yes`. The initial
attempt waited in the kernel's file-lock path before the compositor started.
Remote logins then stalled. Keep stdin null and pass the seat and VT number
through PAM. Confirm that the three disposable units
`y900-display-{guard,seat,rescue}.service` are absent before starting.
The console check requires the patched idle USB getty and no held or
pending console lock. If it fails, stop the experiment. Never stop a
lock holder. Keep a separate authenticated SSH connection available.

## Rehearse the inactive PAM session first

With explicit device access, run the following command using `rehearse`.
This starts a temporary login on seat0 with null stdin, verifies that
the inactive VT8 session leader matches the service PID, checks the
independent rescue process and acknowledges the handshake on VT1.
Neither process requests VT activation in this mode. No test compositor,
card, private D-Bus or observer runs. Inspect the service result and
require `verified return rehearse`, the original unlocked VT1 session,
a successful new SSH login, an idle console lock and all three units
collected. A successful launch of systemd-run alone only confirms startup.
If PAM assigns another seat, leader or VT, investigate offline and keep
the graphical trial disabled.

```sh
cd /run/y900-display-niri
sudo systemd-run --unit=y900-display-guard --collect --service-type=exec \
    -p StandardInput=null -p StandardOutput=journal -p StandardError=journal \
    -p TimeoutStartSec=7s -p RuntimeMaxSec=82s -p TimeoutStopSec=8s -p UMask=0077 -p LimitCORE=0 \
    -p WorkingDirectory="$PWD" /usr/bin/python3 -IBS "$PWD/guard.py" \
    rehearse --user "$USER" --run
```

## Run one approved graphical trial

Repeat the read-only check and transient service command with the selected
mode in place of `rehearse` only after the rehearsal passes and a screen
interruption is approved. Verify the original driver and module digest
independently before the first fixed 120 Hz control. The script also
rejects experimental module parameters in this control. Require visible
continuity and automatic return before moving to a separate driver trial.

- `fixed` runs the graphical control without the refresh policy. Record
  entry, the two halves of the stable card and exit separately. Require
  a clean `fixed.json` from the stock observer (`fixed_120` true).
- `touch` and `motion` require the single-boot DFPS driver. The policy
  starts at four seconds. At twelve seconds tap the center once when
  prompted, or leave the animated trial untouched. The lab requests Off
  at 23 seconds only while healthy. Inspect the manual setting, both
  directions and the return to fixed 120 Hz. Compare the observer segments
  with compositor logs and the operator's view of the panel. An observer
  pass requires four changes in the order 120 → 60 → 120 → 60 → 120,
  at least eight intervals per segment, a fixed-rate tail and no anomalies.
  The launcher checks that the boost follows the tap or animation. An
  operator still needs to check for visible flashes and seam artifacts.
- Run `power` only after the touch and motion controls pass. This holds
  the same static card for about 330 seconds on battery power. Change
  only the outer guard RuntimeMaxSec to 410s for this mode. Require
  the same ambient, brightness, power profile and workload throughout.
  The original unprivileged Linux meter samples 120, 60, 60, 120 Hz
  after 20 s settling per 60 s window. Use `refresh_power.py compare`
  on the four rows in `power.jsonl`. The private output policy owns the
  two changes, so the installed session keeps its original setting.
  No high-rate observer runs alongside the power samples. A tap ends
  the trial. Check the original seat even after interruption.
- `scale` requires the separate scaling profile. In this private session
  the launcher sends one explicit probe datagram after four stable seconds.
  It sets `NIRI_Y900_PRIVATE_PROBE=1920x1280` and disables the keyboard
  trigger. The compositor verifies the seat, card PID, exclusive scene
  and rendered-probe environment before invoking the same TEST_ONLY helper.
  The test socket cannot request a real flip. Require a rendered
  TEST_ONLY result, an increased kernel check count and the same native
  framebuffer on the same plane before and after. No scaled scanout occurs.
  A verified return creates a root-only `scale.passed` in this runtime.
- `half` is a separate one-shot request. Keep the same immutable bundle
  and boot. The guard consumes the probe receipt and samples the native
  2-DMA route before permitting the card process to send the datagram.
  The synthetic scene must be the only fullscreen client. Require ordered
  queue, presentation, restoration start and completion events. Between
  presentation and restoration (120 ms hold), the supervisor must see a
  different 1920×1280 framebuffer on the same primary using four VIGs.
  It must then see the original 3840×2560 framebuffer and two DMA pairs.
  The compositor enforces one 500 ms deadline including the return. If it
  loses ownership it never replays old contents. The supervisor returns
  to the original session on missing evidence or an error. A successful
  trial establishes neither sustained operation nor battery savings.
- `half-power` consumes the resulting `half.passed` receipt under the
  same boot and bundle. Use `RuntimeMaxSec=410s` on the outer guard.
  Keep 120 Hz, scale 2.5, the same brightness and battery supply. Allow
  about 335 s for native, scaled, scaled and native windows. Each window
  settles for at least 20 s then samples for 60 s. The two middle windows
  use a single 168 s hold after verified presentation. The supervisor
  checks the expected buffer and route 16 times per window. Compare the
  four rows with `compare_render.py --dpu-static` from Linux's display
  power directory. A disturbance invalidates the run.
- `portrait-test` and `portrait` use a separate probe receipt on the
  scaling boot. Both use a private copy of the KDL with transform 90.
  The GPU rotates the scene. KMS still uses an unrotated 3840×2560
  destination at 120 Hz. Wait six seconds after the orange circle
  appears in `portrait`, then tap its center once. The down must occur
  while the verified 1920×1280 buffer is active. It starts the protected
  return flip before the normal focus redraw. The card confirms the
  target on release without logging coordinates. Require CONTACT,
  RESTORING, RESTORED, a matching target and the final native KMS route.
  The saved native buffer must match at completion. A subsequent normal
  redraw can use a new native buffer. A 12 s timeout returns without
  credit for a missed tap. This checks a single point on a static card.
- To test the mapping without a person, build a separate lab binary
  with the extra `y900-lab-fixture` feature. Use `portrait-test` followed
  by `portrait-selftest` with that same binary. Only the latter sets
  `NIRI_Y900_PORTRAIT_FIXTURE=1`. Two seconds after presentation the
  compositor rechecks VT, single client, card PID and the live buffer.
  Its test backend sends one fixed point (1091, 727) through the ordinary
  absolute input transform and Wayland delivery. No input is sent to
  the kernel or other sessions. This profile requires a SYNTHETIC marker.
  The manual profile rejects it. This cannot test the physical digitizer.

## Exit and recovery

Tap Exit or press Esc to leave early. Early exit is incomplete. The fixed,
touch and motion trials request return after 27 s. Short probes and flips
finish as soon as the required evidence arrives. The supervisor allows 12
seconds for the first card event and at most 40 seconds after releasing
the graphical launcher. It seals the observer report before switching
back. Even an observer error takes the same return path.

A separate system service watches the supervisor via pidfd and attempts
return on supervisor exit or after 48 seconds from arming. The supervisor
also watches the rescue PID. Both check the original owner and lab identity
before switching from VT8 to VT1. A changed seat, stalled logind or kernel
failure can defeat automatic recovery. Use the independent authenticated
connection to inspect the seat in that case. Do not switch blindly or
stop unrelated units. Rescue never reboots the machine. The
test application uses a private runtime directory, environment and D-Bus.
Do not start the compositor with `--session` or run it as root.

Inspect only the current trial's logs for `GUARD`, `SCREEN` and `Y900 DFPS`.
On any fault or loss of visibility, stop testing. Verify the original
active VT, owner, scale, saved preference, actual scanout and new SSH
login. Confirm all three temporary units have been collected. If restoration
is required, activate the verified original session first. Never target
an unrelated seat. Return to the release driver on the next approved
reboot. Keep only anonymized timings and remove the temporary lab files.

Run `python3 -IB test_session.py` for the host checks. These use synthetic
events, no user session and no display hardware.

The longer `power` and `half-power` sessions have a 355 s supervisor limit. A pulse
from the unprivileged sampler must advance within 5 s. If it stops, the
guard returns to the owner. Each fresh pulse lets the guard renew its own
root-owned rescue marker for 12 s, subject to a 375 s absolute ceiling.
Without the first renewal, the original 48 s rescue remains in force.

On 2026-12-27 an isolated x86_64 VM with systemd 263 exercised real PAM
and VT switching with a mock owner, mock card and no board checks. Rehearsal
stayed on VT1. The normal return took 1.112 s from activation. Killing the
supervisor returned in 0.162 s, stopping it returned in 47.974 s, and
killing the rescue also caused the supervisor to return and fail the run.
All units were collected. After a forced exit inspect the trial's own
private directory and markers, and remove them only after checking the
owner and process exit. The PAM process may log under its session scope.
Filter messages by the start time of this run as well as the service name.
These VM checks do not validate the panel, GPU or the tablet's seat.

## TB522FU graphical controls on 2026-12-27

The private ARM64 binary built with Smithay `59af085` passed KDL validation,
QML lint and all 36 filtered Y900 headless tests. Inactive PAM rehearsals
preserved the original seat. The original driver control produced 3237
continuous 120 Hz intervals in 26.98 s, maximum 8.337 ms. The operator
confirmed both halves stayed visible and entry and exit were normal.

With the single-boot test driver, both motion and touch followed
120 → 60 → 120 → 60 → 120. The motion run had 2631 intervals, the tap
run 2455. Neither had a missing or unclassified interval. Independent
8 s observers in the motion run saw 806 and 799 intervals respectively.
The operator reported synchronous halves, visible touch feedback and no
blackout, flashing or console text. This checks one tap and one synthetic
animation. It does not measure input-to-photon latency, long drags,
application frame rates or the packaged desktop. See the Linux results
directory for the experimental conditions.

On the separate scale-only boot, the initial frame submitted by Qt
sometimes changed before the request. The first comparison against that
startup frame failed. The supervisor now compares two native observations
at least 120 ms apart after the four-second warmup. It still requires the
same plane and the same saved buffer for the untouched return.

With Smithay `51b865e` and the private fixture, both portrait and landscape
passed an independent rendered TEST_ONLY followed by real presentation,
four VIGs and native restoration. In portrait, SYNTHETIC and CONTACT came
2.003 s after presentation and the original framebuffer was confirmed
7 ms later. The separate physical tap on an earlier build had ended the
trial early even though the operator reported a normal picture. Repeat
that manual trial on the current build before claiming hardware touch
acceptance. Continuous app rendering, dragging and video overlays remain
outside these single-frame checks.
