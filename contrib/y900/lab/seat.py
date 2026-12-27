#!/usr/bin/env python3
"""Unprivileged half of a one-shot Y900 graphical display trial."""
import json
import importlib.util
import os
from pathlib import Path
import queue
import re
import socket
import subprocess
import sys
import threading
import time

BASE = Path("/run/y900-display-niri")
NIRI = BASE / "niri"
PARAMS = Path("/sys/module/msm/parameters")
VT = Path("/sys/class/tty/tty0/active")
MODES = ("fixed", "touch", "motion", "scale", "power", "half", "half-power",
         "portrait-test", "portrait", "portrait-selftest")


def require(ok, why):
    if not ok:
        raise RuntimeError(why)


def log(*parts):
    print("SCREEN", f"{time.monotonic():.3f}", *parts, flush=True)


def read(path):
    return path.read_text().strip()


def health():
    require(read(PARAMS / "y900_dfps_fault") == "N" and
            read(PARAMS / "y900_dfps") == "Y", "hardware health changed")
    return int(read(PARAMS / "y900_dfps_switches"))


def output(data, policy):
    require(set(data) == {"DSI-1"}, "unexpected output")
    panel = data["DSI-1"]
    index = panel["current_mode"]
    require(type(index) is int and 0 <= index < len(panel["modes"]), "inactive mode")
    mode = panel["modes"][index]
    if "NIRI_Y900_PORTRAIT" in os.environ:
        require(panel["logical"]["transform"] == "90", "portrait transform absent")
    require((mode["width"], mode["height"]) == (3840, 2560)
            and panel["logical"]["scale"] == 2.5, "geometry changed")
    rate = mode["refresh_rate"]
    require(rate in (60000, 120000) and not panel["vrr_enabled"], "unexpected timing or VRR")
    info = panel.get("y900_dfps")
    if not policy:
        require(info is None and rate == 120000, "unexpected automatic timing")
        return 120, False, False
    require(info is not None and info["fault"] is False and
            info["manual_millihz"] == 120000, "policy missing, faulted or manual rate changed")
    return rate // 1000, info["enabled"], info.get("pending", False)


def message(*args):
    require(read(VT) == "tty8", "lost test VT")
    return subprocess.run([NIRI, "msg", *args], capture_output=True,
                          check=True, timeout=1.5, text=True).stdout


def ipc_path(runtime, pid):
    matches = list(runtime.glob(f"niri.wayland-*.{pid}.sock"))
    if not matches:
        return None
    sock, = matches
    match = re.fullmatch(r"niri\.(wayland-\d+)\." + str(pid) + r"\.sock", sock.name)
    require(match and sock.is_socket() and (runtime / match[1]).is_socket(), "wrong IPC pair")
    require(Path(f"/proc/{pid}/exe").resolve() == NIRI, "wrong binary")
    return str(sock), match[1]


def ready_state(policy, enabled=False, rate=120):
    deadline = time.monotonic() + 1.8
    while True:
        if policy:
            health()
        value = output(json.loads(message("-j", "outputs")), policy)
        if value == (rate, enabled, False):
            log("stable", rate, "enabled", enabled)
            return
        require(time.monotonic() < deadline, "unsettled compositor")
        time.sleep(0.06)


def card_output(stream, events):
    for line in stream:
        event = re.fullmatch(r".*?\bY900_CARD_(READY (?:fixed|motion|touch)|PROMPT|MOTION|TOUCH|TARGET|EXIT)",
                             line.strip())
        if event:
            events.put((time.monotonic(), event[1]))
        elif "LabCard.qml:" in line:
            log("card diagnostic", line.strip()[:200])


def run_power(card, events, compositor, folder, scaling=None):
    spec = importlib.util.spec_from_file_location("meter", BASE / "refresh_power.py")
    meter = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(meter)
    baseline = health() if scaling is None else None
    rows = []
    last = 0

    def alive():
        nonlocal last
        require(card.poll() is None and compositor.poll() is None and events.empty()
                and read(VT) == "tty8", "interrupted power trial")
        if time.monotonic() - last >= 1:
            (folder / "pulse").touch()
            last = time.monotonic()

    def wait(seconds):
        until = time.monotonic() + seconds
        while time.monotonic() < until:
            alive()
            time.sleep(0.1)

    def expect(event, timeout):
        end = time.monotonic() + timeout
        while scaling.empty():
            alive()
            require(time.monotonic() < end, "missing static scale event")
            time.sleep(0.02)
        require(scaling.get_nowait() == event, "unexpected static scale event")

    def verify(delta):
        if scaling is not None:
            require(scaling.empty(), "unexpected frame or early restore")
        else:
            require(health() == baseline + delta, "unexpected policy state")

    if scaling is not None:
        expect("READY", 1)
        wait(4)
        (folder / "preparing").touch(exist_ok=False)
        wait(0.5)
        require((BASE / (folder.name + ".ready")).exists(), "missing native reference")

    # Run the existing unprivileged battery sampler in a separate process.
    # The launcher must remain responsive to early exit and compositor loss.
    for index, (rate, delta) in enumerate(((120, 0), (60, 1), (60, 1), (120, 2))):
        alive()
        if scaling is not None:
            rate = 120
            if index == 1:
                with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
                    sock.settimeout(0.2)
                    sock.sendto(b"1920x1280", str(folder / "xdg/y900-half-once"))
                expect("QUEUED", 0.8)
                expect("PRESENTED", 0.8)
                (folder / "presented").touch(exist_ok=False)
            if index == 3:
                expect("RESTORING", 10)
                (folder / "restoring").touch(exist_ok=False)
                expect("RESTORED", 0.8)
                (folder / "restored").touch(exist_ok=False)
            (folder / f"phase-{index}").touch(exist_ok=False)
        elif index in (1, 3):
            require(health() == baseline + delta - 1, "unexpected timing before switch")
            message("output", "DSI-1", "vrr", "on" if rate == 60 else "off")
            wait(4.5)
        ready_state(scaling is None, rate == 60, rate)
        verify(delta)
        wait(20)
        ready_state(scaling is None, rate == 60, rate)
        log("power window", index + 1, rate)
        with subprocess.Popen(["/usr/bin/python3", "-IB", BASE / "refresh_power.py",
                               "sample", "--hz", str(rate), "--seconds", "60"],
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True) as process:
            try:
                end = time.monotonic() + 64
                while process.poll() is None:
                    alive()
                    require(time.monotonic() < end, "sampler late")
                    verify(delta)
                    time.sleep(0.1)
                require(process.returncode == 0, "incomplete battery sample")
                rows.append(json.loads(process.stdout.read(8192)))
            finally:
                if process.poll() is None:
                    process.kill()
        ready_state(scaling is None, rate == 60, rate)
        verify(delta)
    alive()
    if scaling is None:
        meter.compare(rows)
    else:
        meter.check_battery(rows)
        for row, width in zip(rows, (3840, 1920, 1920, 3840)):
            require(row["state"] == rows[0]["state"] and row["state"]["millihz"] == 120000,
                    "incompatible native scanout")
            row["render"] = [width, width * 2 // 3]
    with (folder / "power.jsonl").open("x") as out:
        for row in rows:
            print(json.dumps(row, allow_nan=False), file=out)
    log("completed power")
    return True


def compositor_events(stream, result):
    for line in stream:
        if "Y900_TEST_READY" in line:
            result.put("PROBE")
            continue
        if "Y900 TEST_ONLY passed for 1920x1280 -> 3840x2560; rendered=true; no flip" in line:
            result.put("TESTED")
        elif "Y900 TEST_ONLY unavailable or failed" in line:
            result.put("REJECTED")
        elif match := re.search(r"\bY900_HALF_([A-Z]+)\b", line):
            result.put(match[1])


def run_scale(card, events, compositor, mode, signals, folder):
    target = mode == "half" and os.environ.get("NIRI_Y900_PORTRAIT") == "90"
    shown = None
    tapped = None
    # A successful session start is not evidence of a successful test.
    stages = (["PROBE", "TESTED"] if mode == "scale" else
              ["READY", "QUEUED", "PRESENTED", "RESTORING", "RESTORED"])
    if target:
        stages.insert(3, "CONTACT")
        if os.environ.get("NIRI_Y900_PORTRAIT_FIXTURE") == "1":
            stages.insert(3, "SYNTHETIC")
    sent = False
    preparing = False
    start = time.monotonic()
    deadline = start + 6
    while True:
        require(card.poll() is None and compositor.poll() is None and read(VT) == "tty8",
                "scale trial interrupted")
        require(time.monotonic() < deadline, "missing scale evidence")
        while not signals.empty():
            signal = signals.get_nowait()
            require(stages and stages.pop(0) == signal, "unexpected or failed scale event")
            require(signal in ("READY", "PROBE") or sent, "unsolicited scale operation")
            if target and signal == "PRESENTED":
                shown = time.monotonic()
            if signal in ("TESTED", "PRESENTED", "CONTACT", "RESTORING", "RESTORED"):
                (folder / signal.lower()).touch(exist_ok=False)
            log("scale", signal)
        while not events.empty():
            at, event = events.get_nowait()
            require(target and tapped is None and event == "TARGET" and shown is not None
                    and at > shown and "CONTACT" not in stages,
                    "unexpected tap or exit")
            tapped = at
            (folder / "tapped").touch(exist_ok=False)
            log("portrait target hit")
        if not stages and (not target or (tapped is not None and time.monotonic() >= tapped + 0.4)):
            ready_state(False)
            return True
        if not sent and stages[0] in ("TESTED", "QUEUED") and time.monotonic() >= start + 4:
            if not preparing:
                (folder / "preparing").touch(exist_ok=False)
                preparing = True
            if not (BASE / (folder.name + ".ready")).exists():
                time.sleep(0.01)
                continue
            with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
                sock.settimeout(0.2)
                path = "xdg/y900-test-once" if mode == "scale" else "xdg/y900-half-once"
                sock.sendto(b"1920x1280", str(folder / path))
            sent = True
            deadline = time.monotonic() + (14 if target else 3 if mode == "scale" else 0.8)
        time.sleep(0.005)


def run_card(card, events, compositor, mode, signals=None):
    policy = mode in ("touch", "motion")
    expected = mode if policy else "fixed"
    start = None
    limit = time.monotonic() + 6
    baseline = last = health() if policy else 0
    enabled = idle = restored = False
    prompt = stimulus = raised = None
    while True:
        require(read(VT) == "tty8" and compositor.poll() is None, "lost active session")
        while not events.empty():
            at, event = events.get_nowait()
            log("card", event)
            if event.startswith("READY "):
                require(start is None and event == "READY " + expected, "card mode mismatch")
                start = at
                folder = Path(os.environ["HOME"]).parent
                if mode in ("power", "half-power"):
                    (folder / "pulse").touch()
                (folder / "visible").touch()
                if mode in ("power", "half-power"):
                    return run_power(card, events, compositor, folder,
                                     signals if mode == "half-power" else None)
                if mode in ("scale", "half"):
                    return run_scale(card, events, compositor, mode, signals, folder)
            elif event == "EXIT":
                return
            elif policy:
                require(idle and start is not None and at >= start + 11,
                        "interaction before the idle control")
                if mode == "touch" and event == "PROMPT" and prompt is None:
                    prompt = at
                elif ((mode == "touch" and event == "TOUCH" and prompt is not None and at >= prompt)
                      or (mode == "motion" and event == "MOTION")) and stimulus is None:
                    stimulus = at
                else:
                    raise RuntimeError("unexpected interaction")
        if card.poll() is not None:
            raise RuntimeError("card exited")
        if start is None:
            require(time.monotonic() < limit, "no graphical frame")
            time.sleep(0.05)
            continue
        elapsed = time.monotonic() - start
        if elapsed >= 27:
            if policy:
                require(restored and health() == baseline + 4, "missing restoration")
                ready_state(True)
            else:
                ready_state(False)
            log("completed", mode, "driver_delta", last - baseline)
            return True
        if policy:
            count = health()
            if last != count:
                log("driver_delta", count - baseline, "at", f"{elapsed:.3f}")
                delta = count - baseline
                require(count == last + 1 and 1 <= delta <= 4, "unexpected switch count")
                if delta == 2:
                    # Touch-down can precede the card's tap (finger release).
                    require(idle and elapsed >= 11, "unexpected early boost")
                    raised = time.monotonic()
                elif delta == 3:
                    require(stimulus is not None and raised is not None and
                            abs(stimulus - raised) < 1.5 and
                            time.monotonic() - raised >= (5 if mode == "motion" else 2.5),
                            "boost did not follow or cover the stimulus")
                elif delta == 4:
                    require(restored, "unexpected extra boost")
                last = count
            if elapsed >= 4 and not enabled:
                require((BASE / (Path(os.environ["HOME"]).parent.name + ".ready")).exists(),
                        "observer not ready")
                ready_state(True)
                require(health() == baseline, "changed during control")
                log("request on")
                message("output", "DSI-1", "vrr", "on")
                ready_state(True, True)
                enabled = True
            # No compositor IPC while its autonomous idle timer is being checked.
            elif elapsed >= 10 and not idle:
                require(count == baseline + 1, "idle transition absent or repeated")
                ready_state(True, True, 60)
                idle = True
            elif elapsed >= 23 and not restored:
                require(count == baseline + 3 and stimulus is not None, "missing activity cycle")
                ready_state(True, True, 60)
                require(health() == count and card.poll() is None, "activity changed during check")
                log("request off")
                message("output", "DSI-1", "vrr", "off")
                ready_state(True)
                require(health() == count + 1, "restoration count mismatch")
                restored = True
        time.sleep(0.05)


def trial(mode, folder, qml):
    target = mode in ("portrait", "portrait-selftest")
    config = BASE / "bench.kdl"
    if mode == "portrait-test" or target:
        mode = "half" if target else "scale"
        base = config.read_text()
        require(base.count("scale 2.5") == 1, "unexpected bench configuration")
        config = folder / "portrait.kdl"
        with config.open("x") as kdl:
            kdl.write(base.replace("scale 2.5", 'scale 2.5\n    transform "90"'))
    policy = mode in ("touch", "motion", "power")
    if policy:
        health()
        require(read(Path("/etc/tb522fu/board")) == "lenovo-tb522fu" and
                b"lenovo,y900" in Path("/sys/firmware/devicetree/base/compatible").read_bytes().split(b"\0"),
                "board not accessible")
    signals = queue.SimpleQueue()
    compositor = subprocess.Popen([NIRI, "-c", config], stdin=subprocess.DEVNULL,
                                  stderr=subprocess.PIPE if mode in ("scale", "half", "half-power") else None,
                                  text=True, errors="replace")
    card = None
    try:
        if compositor.stderr:
            threading.Thread(target=compositor_events, args=(compositor.stderr, signals),
                             daemon=True).start()
        deadline = time.monotonic() + 6
        while True:
            require(compositor.poll() is None and time.monotonic() < deadline, "niri not ready")
            pair = ipc_path(folder / "xdg", compositor.pid)
            if pair:
                os.environ["NIRI_SOCKET"], os.environ["WAYLAND_DISPLAY"] = pair
                break
            time.sleep(0.05)
        ready_state(policy)
        args = [qml, "-platform", "wayland", str(BASE / "LabCard.qml")]
        if policy:
            args += ["--", "--" + mode]
        elif mode == "half-power":
            args += ["--", "--power"]
        elif target:
            args += ["--", "--target"]
            if "NIRI_Y900_PORTRAIT_FIXTURE" in os.environ:
                args += ["--synthetic"]
        events = queue.SimpleQueue()
        card = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, errors="replace", stdin=subprocess.DEVNULL)
        if mode in ("scale", "half", "half-power"):
            name = folder / "xdg/y900-lab-card.pid"
            with os.fdopen(os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as f:
                print(card.pid, file=f)
        threading.Thread(target=card_output, args=(card.stdout, events), daemon=True).start()
        if run_card(card, events, compositor, mode, signals):
            (folder / "success").touch(exist_ok=False)
    finally:
        # Keep the scanout alive until the owner has their VT back.
        (folder / "finished").touch(exist_ok=True)
        deadline = time.monotonic() + 8
        while read(VT) == "tty8" and time.monotonic() < deadline:
            time.sleep(0.05)
        for child in (card, compositor):
            if child and child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=2)


def launch(mode, folder, qml):
    # Set a private runtime after pam_systemd has created the separate session.
    env = {k: v for k, v in os.environ.items() if k in
           {"XDG_SESSION_ID", "XDG_SESSION_CLASS", "XDG_SESSION_TYPE", "XDG_VTNR",
            "XDG_SEAT", "USER", "LOGNAME"}}
    for sub in ("home", "xdg"):
        (folder / sub).mkdir(mode=0o700)
    env.update(HOME=str(folder / "home"), XDG_RUNTIME_DIR=str(folder / "xdg"),
               XDG_SESSION_TYPE="wayland", XDG_SEAT="seat0", XDG_VTNR="8",
               PATH="/usr/bin:/bin", LANG="C.UTF-8", LIBSEAT_BACKEND="logind",
               QT_QPA_PLATFORM="wayland", QT_FORCE_STDERR_LOGGING="1",
               QT_LOGGING_RULES="qml.debug=true", NIRI_DISABLE_SYSTEM_MANAGER_NOTIFY="1",
               RUST_LOG="info,niri::backend::tty::y900_dfps=debug")
    if mode in ("touch", "motion", "power"):
        env["NIRI_Y900_DFPS"] = "1"
    if mode == "portrait-selftest":
        env["NIRI_Y900_PORTRAIT_FIXTURE"] = "1"
    if mode in ("portrait-test", "portrait", "portrait-selftest"):
        env["NIRI_Y900_PORTRAIT"] = "90"
    if mode in ("scale", "portrait-test"):
        env.update(NIRI_Y900_TEST_ONLY="1920x1280", NIRI_Y900_RENDER_SCRATCH="1",
                   NIRI_Y900_PRIVATE_PROBE="1920x1280")
    if mode in ("half", "half-power", "portrait", "portrait-selftest"):
        env["NIRI_Y900_HALF_LAB"] = "1920x1280"
    if mode == "half-power":
        env["NIRI_Y900_STATIC_POWER"] = "168"
    (folder / "waiting").touch()
    release = BASE / (folder.name + ".release")
    for _ in range(320):
        current = read(VT)
        if mode == "rehearse":
            require(current == "tty1", "unexpected VT during rehearsal")
            if release.exists():
                (folder / "rehearsed").touch(exist_ok=False)
                return
        elif current == "tty8" and release.exists():
            os.execve("/usr/bin/dbus-run-session", [
                "dbus-run-session", "--", "/usr/bin/python3", "-IBS", __file__,
                "trial", mode, str(folder), qml], env)
        time.sleep(0.05)
    raise RuntimeError("VT activation timeout")


if __name__ == "__main__":
    stage, test, path, runner = sys.argv[1:]
    private = Path(path)
    require(os.geteuid() != 0 and (test in MODES or (stage == "launch" and test == "rehearse"))
            and private.parent == BASE
            and private.stat().st_uid == os.geteuid(), "invalid lab user or runtime")
    try:
        {"launch": launch, "trial": trial}[stage](test, private, runner)
    except Exception as exc:
        log("stopped", str(exc)[:180])
        (private / "finished").touch(exist_ok=True)
        raise
