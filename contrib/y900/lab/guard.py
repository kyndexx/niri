#!/usr/bin/env python3
"""Bound a single local Y900 niri trial. Runs under a transient system service."""
import argparse
import json
import os
from pathlib import Path
import re
import select
import shutil
import stat
import subprocess
import tempfile
import time

BASE = Path("/run/y900-display-niri")
VT = Path("/sys/class/tty/tty0/active")
PARAMS = Path("/sys/module/msm/parameters")
QML = "/usr/lib/qt6/bin/qml"
UNIT = "y900-display-seat.service"
MODES = ("fixed", "touch", "motion", "scale")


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
    fields = run("loginctl", "show-session", sid, *args).splitlines()
    return dict(line.split("=", 1) for line in fields)


def require_owner(sid, user, foreground=True):
    fields = session(sid)
    expected = dict(Seat="seat0", VTNr="1", Name=user, Type="wayland", Remote="no",
                    Class="user", Service="greetd")
    if foreground:
        expected.update(Active="yes", LockedHint="no")
    require(expected.items() <= fields.items(), "original session changed or locked")
    return fields["Leader"]


def wait_for(predicate, timeout, why):
    deadline = time.monotonic() + timeout
    while not predicate():
        require(time.monotonic() < deadline, why)
        time.sleep(0.05)


def back(sid, user, owner):
    current = active()
    if current == "tty8":
        require(require_owner(sid, user, False) == owner, "lost original owner")
        log("returning to original seat")
        try:
            run("loginctl", "activate", sid, timeout=2)
            wait_for(lambda: active() != "tty8", 1.5, "activation stalled")
        except (RuntimeError, subprocess.SubprocessError):
            if active() == "tty8" and require_owner(sid, user, False) == owner:
                run("chvt", "1", timeout=3)
    require(active() == "tty1" and require_owner(sid, user, False) == owner,
            "different foreground session, no further VT change")
    wait_for(lambda: session(sid).get("Active") == "yes", 2, "original session not active")
    log("original seat active")


def ensure_bundle():
    require(os.geteuid() == 0 and Path(__file__).resolve() == BASE / "guard.py"
            and run("findmnt", "-n", "-o", "FSTYPE", "-T", BASE) == "tmpfs", "wrong lab root")
    for name in ("", "guard.py", "seat.py", "niri", "bench.kdl", "LabCard.qml", "watch_dfps.py"):
        path = BASE / name
        info = path.lstat()
        require(path.resolve() == path and info.st_uid == 0 and not info.st_mode & 0o022
                and (stat.S_ISREG(info.st_mode) and info.st_nlink == 1 if name
                     else stat.S_ISDIR(info.st_mode)), "unsafe trial file")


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
    require(active() == "tty1", "original VT not active")
    sid = run("loginctl", "show-seat", "seat0", "-p", "ActiveSession", "--value")
    owner = require_owner(sid, user)
    sessions = run("loginctl", "show-seat", "seat0", "-p", "Sessions", "--value").split()
    require(sid in sessions and all(session(i).get("VTNr") != "8" for i in sessions),
            "VT occupied")
    require(run("systemctl", "show", "getty@tty8.service", "-p", "ActiveState", "--value")
            == "inactive" and run("systemctl", "show", UNIT, "-p", "LoadState", "--value")
            == "not-found", "reserved seat in use")
    if Path("/dev/vcs8").exists():
        require(subprocess.run(["fuser", "-s", "/dev/tty8"], timeout=2).returncode == 1,
                "tty8 has a user")
    panel, = Path("/sys/class/drm").glob("card*-DSI-1")
    require((panel / "dpms").read_text().strip() == "On" and
            (panel / "enabled").read_text().strip() == "enabled", "panel not on")
    require(int(Path("/sys/class/power_supply/qcom-battmgr-bat/capacity").read_text()) >= 40,
            "low battery")
    if mode != "fixed":
        require((PARAMS / "y900_dfps_fault").read_text().strip() == "N" and
                (PARAMS / "y900_test_only_safe").read_text().strip() == "Y", "driver not ready")
        require((PARAMS / "y900_dfps").read_text().strip() == ("N" if mode == "scale" else "Y"),
                "wrong profile")
    log("ready", mode)
    return sid, owner, panel


def start_user(folder, user, mode):
    # pam_systemd accepts XDG_SEAT and XDG_VTNR without opening a controlling
    # terminal. Do not lock /dev/console to set up stdin or reset the tty.
    run("systemd-run", "--unit=" + UNIT, "--quiet", "--collect", "--service-type=exec",
        "--property=User=" + user, "-p", "PAMName=login", "-p", "TimeoutStartSec=7s",
        "-p", "StandardInput=null", "-p", "StandardOutput=journal", "-p", "StandardError=journal",
        "-p", "WorkingDirectory=" + str(BASE), "-p", "UMask=0077",
        "-p", "RuntimeMaxSec=65s", "-p", "TimeoutStopSec=4s", "-p", "LimitCORE=0",
        "--setenv=XDG_SESSION_TYPE=wayland", "--setenv=XDG_SESSION_CLASS=user",
        "--setenv=XDG_SEAT=seat0", "--setenv=XDG_VTNR=8",
        "/usr/bin/python3", "-IBS", BASE / "seat.py", "launch", mode, folder, QML, timeout=5)
    wait_for(lambda: (folder / "waiting").exists(), 5, "no PAM session")
    sessions = run("loginctl", "show-seat", "seat0", "-p", "Sessions", "--value").split()
    found = []
    for sid in sessions:
        info = session(sid)
        if info.get("VTNr") == "8":
            require(info["Name"] == user and info["Seat"] == "seat0" and
                    info["Service"] == "login" and info["Remote"] == "no", "unknown tty8 session")
            found.append(sid)
    require(len(found) == 1, "no unique tty8 session")
    return found[0]


def start_observer(panel):
    card = panel.name.split("-")[0]
    require(re.fullmatch(r"card[0-9]+", card), "invalid DRM device")
    with (Path("/dev/dri") / card).open("rb", buffering=0) as handle:
        fd = handle.fileno()
        observer = subprocess.Popen(["/usr/bin/python3", "-IBS", BASE / "watch_dfps.py",
                                     "--fd", str(fd), "--seconds", "40"],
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


def finish_observer(observer, mode):
    observer.terminate()
    result = json.loads(observer.communicate(timeout=2)[0])
    require(not result.get("error"), "observer failure")
    # A root-owned relative-time report only. Keep runtime files out of the home directory.
    result = {k: v for k, v in result.items() if not k.startswith("first_")}
    dest = BASE / (mode + ".json")
    dest.write_text(json.dumps(result) + "\n")
    log("observed", result.get("events"), "changes", result.get("driver_delta"),
        "agree", result["cadence_and_driver_agree"])


def supervise(sid, user, owner, mode, panel, folder):
    observer = None
    ok = BASE / (folder.name + ".ready")
    try:
        lab = start_user(folder, user, mode)
        require(active() in ("tty1", "tty8") and require_owner(sid, user, False) == owner,
                "unexpected seat before activation")
        run("loginctl", "activate", lab)
        wait_for(lambda: active() == "tty8", 2, "activation failed")
        log("lab active")
        limit = time.monotonic() + 44
        while active() == "tty8" and not (folder / "finished").exists():
            require(time.monotonic() < limit, "hard deadline")
            if mode in ("touch", "motion") and not observer and (folder / "visible").exists():
                observer = start_observer(panel)
                ok.touch(exist_ok=False)
            if observer and observer.poll() is not None:
                raise RuntimeError("observer exited early")
            time.sleep(0.06)
    finally:
        try:
            if observer:
                finish_observer(observer, mode)
        finally:
            # The unprivileged launcher waits until this VT handoff before exiting.
            back(sid, user, owner)
            ok.unlink(missing_ok=True)
            if not (folder / "waiting").exists():
                run("systemctl", "--no-block", "stop", UNIT)


def main():
    import pwd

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
            wait_for(lambda: run("systemctl", "show", UNIT, "-p", "LoadState", "--value")
                     == "not-found", 7, "lab session still exiting")
            require(folder.parent == BASE and folder.is_dir() and not folder.is_symlink(),
                    "runtime changed")
            shutil.rmtree(folder)
            log("temporary user directory removed")


if __name__ == "__main__":
    main()
