#!/usr/bin/env python3
"""Bound a single local Y900 niri trial. Runs under a transient system service."""
import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
import select
import shutil
import stat
import subprocess
import sys
import tempfile
import time

BASE = Path("/run/y900-display-niri")
VT = Path("/sys/class/tty/tty0/active")
PARAMS = Path("/sys/module/msm/parameters")
QML = "/usr/lib/qt6/bin/qml"
UNIT = "y900-display-seat.service"
RESCUE = "y900-display-rescue.service"
MODES = ("rehearse", "fixed", "touch", "motion", "scale", "power", "half", "half-power",
         "portrait-test", "portrait", "portrait-selftest")


def route_mode(mode):
    return {"portrait-test": "scale", "portrait": "half", "portrait-selftest": "half"}.get(mode, mode)


def receipt(mode):
    if mode in ("portrait-test", "portrait", "portrait-selftest"):
        return BASE / "portrait-test.passed"
    return BASE / ("half.passed" if mode == "half-power" else "scale.passed")


def log(*parts):
    print("GUARD", f"{time.monotonic():.3f}", *parts, flush=True)


def require(ok, msg):
    if not ok:
        raise RuntimeError(msg)


def run(*args, timeout=3):
    return subprocess.run(args, check=True, capture_output=True, text=True,
                          timeout=timeout).stdout.strip()


def active():
    return VT.read_text().strip()


def session(sid):
    require(re.fullmatch(r"[a-zA-Z0-9]+", sid), "session id")
    keys = "Seat,Active,Name,VTNr,Type,Remote,LockedHint,Class,Service,Leader"
    args = [a for key in keys.split(",") for a in ("-p", key)]
    fields = run("loginctl", "show-session", sid, "--all", *args, timeout=1.5).splitlines()
    return dict(line.split("=", 1) for line in fields)


def require_owner(sid, user, foreground=True):
    fields = session(sid)
    expected = dict(Seat="seat0", VTNr="1", Name=user, Type="wayland", Remote="no",
                    Class="user", Service="greetd")
    if foreground:
        expected.update(Active="yes", LockedHint="no")
    require(expected.items() <= fields.items(), "original session changed or locked")
    leader = fields["Leader"]
    require(leader.isdecimal() and int(leader) > 1, "bad original leader")
    return leader


def wait_for(predicate, timeout, why):
    deadline = time.monotonic() + timeout
    while not predicate():
        require(time.monotonic() < deadline, why)
        time.sleep(0.05)


def check_console():
    # Stage the reviewed read-only USB-getty checker alongside guard.py.
    run("/usr/bin/python3", "-IBS", BASE / "check_console.py", timeout=6)


def seat_sessions():
    return run("loginctl", "show-seat", "seat0", "-p", "Sessions", "--value",
               timeout=1.5).split()


def verify_lab(sid, user, leader, foreground):
    expected = dict(Seat="seat0", VTNr="8", Name=user, Type="wayland", Remote="no",
                    Class="user", Service="login", Leader=leader)

    def synchronized():
        fields = session(sid)
        require(expected.items() <= fields.items(), "trial identity changed")
        return fields.get("Active") == ("yes" if foreground else "no")

    if foreground:
        # The kernel may report tty8 before logind updates Active.
        wait_for(synchronized, 1.5, "trial activity did not settle")
    else:
        require(synchronized(), "trial already active")


def check_source(sid, user, lab, leader):
    # A crashed compositor can already have lost its PAM session. Never
    # switch away from a replacement login or a newly started getty.
    sessions = seat_sessions()
    require(sid in sessions and set(sessions) <= {sid, lab}, "unexpected seat occupant")
    if lab in sessions:
        verify_lab(lab, user, leader, True)
    else:
        require(run("systemctl", "show", "getty@tty8.service", "-p", "ActiveState",
                    "--value", timeout=1) == "inactive", "unexpected getty")


def back(sid, user, owner, lab, leader):
    def safe_to_return():
        if active() != "tty8":
            return False
        check_source(sid, user, lab, leader)
        require(require_owner(sid, user, False) == owner, "lost original owner")
        return active() == "tty8"

    require(active() in ("tty1", "tty8"), "unrelated VT")
    if safe_to_return():
        log("returning to original seat")
        try:
            run("loginctl", "activate", sid, timeout=2)
            wait_for(lambda: active() != "tty8", 1.5, "activation stalled")
        except (RuntimeError, OSError, subprocess.SubprocessError):
            if safe_to_return():
                run("chvt", "1", timeout=3)
    wait_for(lambda: active() == "tty1" and session(sid).get("Active") == "yes",
             2, "original session not active")
    require(require_owner(sid, user, False) == owner and active() == "tty1",
            "different foreground session, no further VT change")
    log("original seat active")


def rescue(mode, name, parent, *identity):
    ensure_bundle()
    require(mode in MODES and re.fullmatch(r"private-[a-z0-9_]+", name), "invalid rescue")
    marker = BASE / (name + ".armed")
    # The pidfd stays tied to this supervisor even after PID reuse.
    fd = os.pidfd_open(int(parent))
    try:
        marker.touch(exist_ok=False)
        limit = time.monotonic() + 48
        if mode in ("power", "half-power"):
            hard = time.monotonic() + 375
            stamp = marker.stat().st_mtime_ns
        while marker.exists():
            if mode in ("power", "half-power"):
                try:
                    update = marker.stat().st_mtime_ns
                except FileNotFoundError:
                    break
                if update != stamp:
                    stamp = update
                    limit = min(hard, time.monotonic() + 12)
            if select.select([fd], [], [], 0.1)[0] or time.monotonic() >= limit:
                if not marker.exists():
                    break
                if mode != "rehearse":
                    log("independent rescue triggered")
                    # An activation already submitted to logind can outlive
                    # the guard process. Allow that request to settle first.
                    if active() == "tty1":
                        time.sleep(2)
                    back(*identity)
                else:
                    log("rehearsal rescue triggered without activation")
                break
    finally:
        os.close(fd)
        marker.unlink(missing_ok=True)
        for suffix in (".release", ".ready"):
            (BASE / (name + suffix)).unlink(missing_ok=True)


def arm(mode, folder, identity):
    marker = BASE / (folder.name + ".armed")
    require(not marker.exists(), "unexpected rescue marker")
    run("systemd-run", "--unit=" + RESCUE, "--quiet", "--collect", "--service-type=exec",
        "-p", "StandardInput=null", "-p", "StandardOutput=journal", "-p", "StandardError=journal",
        "-p", "TimeoutStartSec=3s", "-p", "RuntimeMaxSec=400s" if mode in ("power", "half-power") else "RuntimeMaxSec=70s",
        "-p", "TimeoutStopSec=3s",
        "-p", "UMask=0077", "-p", "LimitCORE=0", "/usr/bin/python3", "-IBS",
        BASE / "guard.py", "_rescue", mode, folder.name, str(os.getpid()), *identity, timeout=4)
    wait_for(marker.exists, 2, "rescue not armed")
    return marker


def ensure_armed(marker):
    require(marker.exists() and run("systemctl", "is-active", RESCUE, timeout=1) == "active",
            "rescue unavailable")


def watch_rescue(stack):
    pid = run("systemctl", "show", RESCUE, "-p", "MainPID", "--value", timeout=1)
    require(pid.isdecimal() and int(pid) > 1, "rescue has no process")
    fd = os.pidfd_open(int(pid))
    stack.callback(os.close, fd)

    def check():
        require(not select.select([fd], [], [], 0)[0], "rescue exited")

    return check


def ensure_bundle():
    require(os.geteuid() == 0 and Path(__file__).resolve() == BASE / "guard.py"
            and run("findmnt", "-n", "-o", "FSTYPE", "-T", BASE) == "tmpfs", "wrong lab root")
    for name in ("", "guard.py", "seat.py", "niri", "bench.kdl", "LabCard.qml",
                 "watch_dfps.py", "check_console.py", "refresh_power.py", "scale_route.py"):
        path = BASE / name
        info = path.lstat()
        require(path.resolve() == path and info.st_uid == 0 and not info.st_mode & 0o022
                and (stat.S_ISREG(info.st_mode) and info.st_nlink == 1 if name
                     else stat.S_ISDIR(info.st_mode)), "unsafe trial file")


def check_panel(panel):
    enabled = [p.parent for p in Path("/sys/class/drm").glob("card*-*/enabled")
               if p.read_text().strip() == "enabled"]
    require(enabled == [panel] and (panel / "dpms").read_text().strip() == "On",
            "require the internal panel alone")
    card = panel.name.split("-")[0].removeprefix("card")
    snapshot = (Path("/sys/kernel/debug/dri") / card / "state").read_text()
    modes = [line.split('": ')[-1] for line in snapshot.splitlines()
             if 'mode: "' in line and '": 0 ' not in line]
    require(len(modes) == 1 and re.fullmatch(
        r"120 1434576 3840 4000 4052 4180 2560 2586 2588 2860 0x4[08] 0x0", modes[0]),
        "require fixed native 120 Hz")


def preflight(user, mode):
    import pwd

    ensure_bundle()
    require(Path("/etc/tb522fu/board").read_text().strip() == "lenovo-tb522fu"
            and os.uname().machine == "aarch64" and not Path("/etc/y900-display-once/armed").exists(),
            "board or boot ticket")
    require(all(os.access(p, os.X_OK) for p in (QML, "/usr/bin/dbus-run-session", "/usr/bin/chvt")),
            "missing user runtime")
    require(re.fullmatch("[a-z_][a-z0-9_-]*", user) and pwd.getpwnam(user).pw_uid >= 1000,
            "invalid desktop account")
    check_console()
    require(active() == "tty1", "original VT not active")
    sid = run("loginctl", "show-seat", "seat0", "-p", "ActiveSession", "--value")
    owner = require_owner(sid, user)
    require(seat_sessions() == [sid], "additional seat session")
    require(run("systemctl", "show", "getty@tty8.service", "-p", "ActiveState", "--value")
            == "inactive", "getty in use")
    for unit in (UNIT, RESCUE):
        require(run("systemctl", "show", unit, "-p", "LoadState", "--value")
                == "not-found", "reserved unit in use")
    if Path("/dev/vcs8").exists():
        require(subprocess.run(["fuser", "-s", "/dev/tty8"], timeout=2).returncode == 1,
                "tty8 has a user")
    panel, = Path("/sys/class/drm").glob("card*-DSI-1")
    check_panel(panel)
    require(int(Path("/sys/class/power_supply/qcom-battmgr-bat/capacity").read_text()) >= 40,
            "low battery")
    if mode == "fixed":
        require(not any((PARAMS / key).exists() for key in
                        ("y900_dfps", "y900_dfps_fault", "y900_test_only_safe")),
                "use original driver for fixed control")
    elif mode != "rehearse":
        require((PARAMS / "y900_dfps_fault").read_text().strip() == "N" and
                (PARAMS / "y900_test_only_safe").read_text().strip() == "Y", "driver not ready")
        scaling = route_mode(mode) in ("scale", "half", "half-power")
        require((PARAMS / "y900_dfps").read_text().strip() == ("N" if scaling else "Y"),
                "wrong profile")
        if scaling:
            scale_health()
            ticket = receipt(mode)
            if route_mode(mode) in ("half", "half-power"):
                info = ticket.lstat()
                require(stat.S_ISREG(info.st_mode) and info.st_uid == 0 and info.st_nlink == 1
                        and info.st_mode & 0o777 == 0o600 and ticket.read_text() == str(scale_health()),
                        "missing or stale probe result")
            else:
                require(not os.path.lexists(ticket), "existing probe result")
    log("ready", mode)
    return sid, owner, panel


def start_user(folder, user, mode, sid):
    # pam_systemd accepts XDG_SEAT and XDG_VTNR without opening a controlling
    # terminal. Do not lock /dev/console to set up stdin or reset the tty.
    run("systemd-run", "--unit=" + UNIT, "--quiet", "--collect", "--service-type=exec",
        "--property=User=" + user, "-p", "PAMName=login", "-p", "TimeoutStartSec=7s",
        "-p", "StandardInput=null", "-p", "StandardOutput=journal", "-p", "StandardError=journal",
        "-p", "WorkingDirectory=" + str(BASE), "-p", "UMask=0077",
        "-p", "RuntimeMaxSec=395s" if mode in ("power", "half-power") else "RuntimeMaxSec=65s",
        "-p", "TimeoutStopSec=4s", "-p", "LimitCORE=0",
        "--setenv=XDG_SESSION_TYPE=wayland", "--setenv=XDG_SESSION_CLASS=user",
        "--setenv=XDG_SEAT=seat0", "--setenv=XDG_VTNR=8",
        "/usr/bin/python3", "-IBS", BASE / "seat.py", "launch", mode, folder, QML, timeout=5)
    wait_for(lambda: (folder / "waiting").exists(), 5, "no PAM session")
    leader = run("systemctl", "show", UNIT, "-p", "MainPID", "--value", timeout=1)
    require(leader.isdecimal() and int(leader) > 1, "no trial process")
    sessions = seat_sessions()
    require(len(sessions) == 2 and sid in sessions, "no unique trial session")
    lab, = set(sessions) - {sid}
    verify_lab(lab, user, leader, False)
    return lab, leader


def start_observer(panel, mode):
    card = panel.name.split("-")[0]
    require(re.fullmatch(r"card[0-9]+", card), "invalid DRM device")
    with (Path("/dev/dri") / card).open("rb", buffering=0) as handle:
        fd = handle.fileno()
        observer = subprocess.Popen(["/usr/bin/python3", "-IBS", BASE / "watch_dfps.py",
                                     "--fd", str(fd), "--seconds", "40",
                                     *(["--fixed-control"] if mode == "fixed" else [])],
                                    pass_fds=(fd,), stdout=subprocess.PIPE, text=True)
    try:
        require(select.select([observer.stdout], [], [], 1.6)[0] and
                observer.stdout.readline().strip() == "READY", "no IRQ observer")
    except BaseException:
        observer.terminate()
        observer.wait(timeout=2)
        raise
    log("observer ready")
    return observer


def verify_cadence(result):
    require(result.get("cadence_and_driver_agree") is True and not result.get("error")
            and result.get("driver_delta") == 4 and result.get("anomalies") == []
            and result.get("missing") == result.get("unclassified") == 0,
            "unverified driver changes or inconsistent cadence")
    rates = [120, 60, 120, 60, 120]
    segments = result["segments"]
    require([s["hz"] for s in segments] == rates and
            all(s["intervals"] >= 8 for s in segments)
            and [(c["from_hz"], c["to_hz"]) for c in result["changes"]]
            == list(zip(rates, rates[1:])), "wrong transition sequence")
    # READY must precede the first request at t=4. The card ends at t=27.
    require(result["elapsed_ms"] >= 22000 and result["crtc_span_ms"] >= 22000
            and segments[-1]["end_ms"] - segments[-1]["start_ms"] >= 1000,
            "incomplete observation or missing fixed-rate tail")


def finish_observer(observer, mode):
    observer.terminate()
    try:
        result = json.loads(observer.communicate(timeout=2)[0])
    except subprocess.TimeoutExpired:
        observer.kill()
        raise
    require(not result.get("error"), "observer failure")
    # A root-owned relative-time report only. Keep runtime files out of the home directory.
    result = {k: v for k, v in result.items() if not k.startswith("first_")}
    dest = BASE / (mode + ".json")
    dest.write_text(json.dumps(result) + "\n")
    log("observed", result.get("events"), "changes", result.get("driver_delta"),
        "agree", result.get("fixed_120", result["cadence_and_driver_agree"]))
    require(observer.returncode == 0, "observer rejected sample")
    if mode == "fixed":
        require(result.get("fixed_120") is True and result["driver_delta"] is None,
                "unverified original timing")
    else:
        verify_cadence(result)


def supervise(sid, user, owner, mode, panel, folder):
    with ExitStack() as stack:
        run_supervised(sid, user, owner, mode, panel, folder, stack)


def collect_power(folder, verified=None):
    path = folder / "power.jsonl"
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        info = os.fstat(f.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_uid == folder.stat().st_uid
                and info.st_nlink == 1 and 0 < info.st_size < 8192, "invalid power report")
        data = f.read(8192)
    require(len(data) == info.st_size and len(data.splitlines()) == 4, "partial power report")
    if verified is not None:
        records = []
        for row, expected, checks in zip(data.splitlines(), (3840, 1920, 1920, 3840), verified):
            result = json.loads(row)
            require(checks == 16 and result["render"] == [expected, expected * 2 // 3],
                    "route evidence mismatch")
            result["route_samples"] = checks
            result["kms_route"] = "4-VIG" if expected == 1920 else "2-DMA"
            records.append(json.dumps(result, allow_nan=False))
        data = ("\n".join(records) + "\n").encode("ascii")
    with (BASE / "power.jsonl").open("xb") as report:
        report.write(data)


def scale_health():
    for key, expected in (("y900_dfps", "N"), ("y900_dfps_switches", "0"),
                          ("y900_test_only_safe", "Y"), ("y900_dfps_fault", "N")):
        require((PARAMS / key).read_text().strip() == expected, "unsafe scale driver")
    count = int((PARAMS / "y900_2x_checks").read_text())
    require(count >= 0, "invalid scale counter")
    return count


def snapshot(panel, half):
    spec = importlib.util.spec_from_file_location("route", BASE / "scale_route.py")
    route = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(route)
    card = panel.name.split("-")[0].removeprefix("card")
    text = (Path("/sys/kernel/debug/dri") / card / "state").read_text()
    result = route.inspect_route(text, half)
    # Keep object identities in memory only. Smithay additionally checks MODE_ID.
    plane, = [body for body in re.split(r"(?m)^(?=(?:plane|crtc|connector)\[)", text)
              if body.startswith("plane[") and re.search(r"(?m)^\s+fb=[1-9]", body)]
    log("route", result["kms_route"])
    return plane.splitlines()[0], route.field(plane, "fb")


def verify_route(native, observed, half):
    require(native[0] == observed[0], "primary changed")
    require((native[1] != observed[1]) == half, "unexpected framebuffer")


def run_supervised(sid, user, owner, mode, panel, folder, stack):
    profile = mode
    mode = route_mode(profile)
    observer = None
    native = None
    startup = settled = None
    scaled = None
    phase = -1
    sample_after = None
    verified = [0] * 4
    verify_after = None
    presented = False
    hit = False
    if mode in ("half", "scale", "half-power"):
        baseline = scale_health()
        if mode in ("half", "half-power"):
            receipt(profile).unlink()
    ok = BASE / (folder.name + ".ready")
    lab, leader = start_user(folder, user, profile, sid)
    identity = sid, user, owner, lab, leader
    armed = arm(mode, folder, identity)
    release = BASE / (folder.name + ".release")
    attempted = False
    try:
        check_console()
        verify_lab(lab, user, leader, False)
        ensure_armed(armed)
        check_rescue = watch_rescue(stack)
        require(require_owner(sid, user) == owner and active() == "tty1",
                "unexpected seat before activation")
        check_panel(panel)
        check_rescue()
        if mode == "rehearse":
            release.touch(exist_ok=False)
            wait_for(lambda: (folder / "rehearsed").exists(), 2, "no rehearsal acknowledgement")
            require(require_owner(sid, user) == owner and active() == "tty1",
                    "original seat changed during rehearsal")
            check_rescue()
            log("inactive PAM rehearsal acknowledged")
            return

        attempted = True
        try:
            run("loginctl", "activate", lab)
        except subprocess.TimeoutExpired:
            if active() == "tty1":
                time.sleep(2)
            raise
        wait_for(lambda: active() == "tty8", 2, "activation failed")
        verify_lab(lab, user, leader, True)
        ensure_armed(armed)
        check_rescue()
        release.touch(exist_ok=False)
        log("lab active")
        limit = time.monotonic() + (355 if mode in ("power", "half-power") else 40)
        visible_by = time.monotonic() + 12
        pulse = None
        pulse_deadline = visible_by
        while not (folder / "finished").exists():
            check_rescue()
            require(active() == "tty8" and armed.exists(), "lost trial or rescue")
            require(time.monotonic() < limit, "hard deadline")
            visible = (folder / "visible").exists()
            require(visible or time.monotonic() < visible_by, "test card absent")
            if mode in ("power", "half-power") and visible:
                current = (folder / "pulse").lstat().st_mtime_ns
                require(time.monotonic() < pulse_deadline, "power sampler stalled")
                if pulse != current:
                    pulse = current
                    pulse_deadline = time.monotonic() + 5
                    os.utime(armed)
            if mode in ("fixed", "touch", "motion") and not observer and visible:
                observer = start_observer(panel, mode)
                ok.touch(exist_ok=False)
            if observer and observer.poll() is not None:
                raise RuntimeError("observer exited early")
            if mode in ("half", "scale", "half-power") and visible and native is None:
                # QML READY only promises submission. Initial configure,
                # focus and buffer turnover may still be in progress.
                if startup is None:
                    startup = snapshot(panel, False)
                if (folder / "preparing").exists():
                    if settled is None:
                        settled = snapshot(panel, False)
                        verify_after = time.monotonic() + 0.12
                    elif time.monotonic() >= verify_after:
                        native = snapshot(panel, False)
                        verify_route(settled, native, False)
                        log("startup buffer changed", startup != native)
                        require(scale_health() == baseline, "premature scaling request")
                        ok.touch(exist_ok=False)
            if mode in ("half", "half-power") and not presented and (folder / "presented").exists():
                scaled = snapshot(panel, True)
                verify_route(native, scaled, True)
                require(not (folder / "restoring").exists(), "missed half observation")
                presented = True
            if profile in ("portrait", "portrait-selftest") and not hit and (folder / "tapped").exists():
                require(presented and (folder / "contact").exists(), "missing scaled touch down")
                hit = True
                log("scaled target verified")
            if mode == "half-power":
                if phase < 3 and (folder / f"phase-{phase + 1}").exists():
                    phase += 1
                    sample_after = time.monotonic() + 1
                # Stay clear of transitions. Require the same buffer during
                # the settling period and each full 60 s measurement.
                if sample_after and verified[phase] < 16 and time.monotonic() >= sample_after:
                    half = phase in (1, 2)
                    require(snapshot(panel, half) == (scaled if half else native),
                            "static scanout buffer changed")
                    scale_health()
                    verified[phase] += 1
                    sample_after += 5
            time.sleep(0.008 if mode == "half" else 0.06)
        check_rescue()
        require((folder / "success").exists() and active() == "tty8",
                "trial stopped before completion")
        require(profile not in ("portrait", "portrait-selftest") or hit, "no verified scaled tap")
        check_panel(panel)
        if mode in ("half", "scale", "half-power"):
            require(native is not None and scale_health() > baseline, "no verified scaler check")
            if mode in ("half", "half-power"):
                require(presented and (folder / "restored").exists(), "incomplete flip evidence")
            else:
                require((folder / "tested").exists(), "no rendered TEST_ONLY")
            restored = snapshot(panel, False)
            if hit:
                # Smithay checked the original FB at flip completion. A
                # normal client redraw after touch may already have used
                # another native buffer by the time the finger lifted.
                verify_route(scaled, restored, True)
            else:
                verify_route(native, restored, False)
        if mode in ("power", "half-power"):
            if mode == "half-power":
                require(verified == [16] * 4, "incomplete route evidence")
            collect_power(folder, verified if mode == "half-power" else None)
    finally:
        try:
            # Seal the sample before the VT handoff. Never make recovery
            # depend on the observer's exit code, report or timing.
            if observer:
                finish_observer(observer, mode)
        finally:
            try:
                if attempted:
                    back(*identity)
                armed.unlink(missing_ok=True)
            finally:
                release.unlink(missing_ok=True)
                ok.unlink(missing_ok=True)


def main():
    import pwd

    if sys.argv[1:2] == ["_rescue"]:
        require(os.getppid() == 1 and os.environ.get("INVOCATION_ID"), "use rescue service")
        rescue(*sys.argv[2:])
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=MODES)
    parser.add_argument("--user", required=True)
    parser.add_argument("--run", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    sid, owner, panel = preflight(args.user, args.mode)
    if not args.run:
        return
    require(os.getppid() == 1 and os.environ.get("INVOCATION_ID"), "use transient guard service")
    require(shutil.rmtree.avoids_symlink_attacks, "safe runtime cleanup unavailable")
    folder = Path(tempfile.mkdtemp(prefix="private-", dir=BASE))
    account = pwd.getpwnam(args.user)
    os.chown(folder, account.pw_uid, account.pw_gid)
    try:
        supervise(sid, args.user, owner, args.mode, panel, folder)
    finally:
        if active() != "tty8":
            for unit in (UNIT, RESCUE):
                wait_for(lambda: run("systemctl", "show", unit, "-p", "LoadState", "--value")
                         == "not-found", 18, "trial service still exiting")
            require(folder.parent == BASE and folder.is_dir() and not folder.is_symlink(),
                    "runtime changed")
            shutil.rmtree(folder)
            log("temporary user directory removed")
    wait_for(lambda: seat_sessions() == [sid], 3, "trial PAM session still exiting")
    require(require_owner(sid, args.user, False) == owner
            and active() == "tty1", "owner not restored")
    check_console()
    if args.mode in ("scale", "half", "portrait-test"):
        with (BASE / (args.mode + ".passed")).open("x") as passed:
            passed.write(str(scale_health()))
    log("verified return", args.mode)


if __name__ == "__main__":
    main()
