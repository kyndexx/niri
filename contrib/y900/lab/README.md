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
   `y900/display/watch_dfps.py` in a new root-owned `/run/y900-display-niri`.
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
sudo python3 -IBS ./guard.py fixed --user "$USER"
```

Do not use `StandardInput=tty`, `tty-fail` or `TTYReset=yes`. The initial
attempt waited in the kernel's file-lock path before the compositor started.
Remote logins then stalled. Keep stdin null and pass the seat and VT number
through PAM. Use the exact disposable unit names and check that neither unit
is present before starting a trial.

## Run one approved trial

```sh
cd /run/y900-display-niri
sudo systemd-run --unit=y900-display-guard --collect --service-type=exec \
    -p RuntimeMaxSec=82s -p TimeoutStopSec=8s -p UMask=0077 -p LimitCORE=0 \
    -p WorkingDirectory="$PWD" /usr/bin/python3 -IBS "$PWD/guard.py" \
    fixed --user "$USER" --run
```

- `fixed` runs the graphical control without the refresh policy. Record
  entry, the two halves of the stable card and exit separately.
- `touch` and `motion` require the single-boot DFPS driver. The policy
  starts at four seconds. At twelve seconds tap the center once when
  prompted, or leave the animated trial untouched. The lab requests Off
  at 23 seconds only while healthy. Inspect the manual setting, both
  directions and the return to fixed 120 Hz. Compare the observer segments
  with compositor logs and the operator's view of the panel. An observer
  pass alone cannot establish the direction sequence or visible continuity.
- `scale` requires the separate scaling profile. The deliberate probe chord
  is documented in the [probe instructions](../README.md#experimental-run-boundary).
  No automatic change of resolution or real scaled scanout occurs here.

## Exit and recovery

Tap Exit or press Esc to leave early. After 27 seconds the user process
requests return. The supervisor bounds the session independently and
returns to the same owner before stopping the trial compositor. The
test application uses a private runtime directory, environment and D-Bus.
Do not start the compositor with `--session` or run it as root.

Inspect only the current trial's logs for `GUARD`, `SCREEN` and `Y900 DFPS`.
On any fault or loss of visibility, stop testing. Verify the original
active VT, owner, scale, saved preference, actual scanout and new SSH
login. Confirm both temporary units have been collected. If restoration
is required, activate the verified original session first. Never target
an unrelated seat. Return to the release driver on the next approved
reboot. Keep only anonymized timings and remove the temporary lab files.

Run `python3 -IB test_session.py` for the host checks. These use synthetic
events, no user session and no display hardware.
