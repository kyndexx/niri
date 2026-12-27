"""Exercise exclusive-session fail-safes without a DRM device or a seat."""
import importlib.util
import io
from contextlib import ExitStack
from pathlib import Path
import unittest
from unittest.mock import patch, Mock


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


guard = load("guard")
seat = load("seat")


def panel(fps=120, **status):
    state = dict(manual_millihz=120000, enabled=True, fault=False)
    state.update(status)
    return {"DSI-1": dict(current_mode=0, modes=[dict(width=3840, height=2560,
                            refresh_rate=fps * 1000)], logical={"scale": 2.5},
                            vrr_enabled=False, y900_dfps=state)}


class Checks(unittest.TestCase):
    def test_ipc_tracks_hardware_separately_from_the_fixed_choice(self):
        self.assertEqual(seat.output(panel(60), True), (60, True, False))
        self.assertEqual(seat.output(panel(120, pending=True), True), (120, True, True))
        for bad in (panel(30), panel(60, manual_millihz=60000), panel(fault=True),
                    {**panel(), "DP-1": {}}):
            with self.assertRaises(RuntimeError):
                seat.output(bad, True)

    def test_control_has_no_experimental_state_or_vrr(self):
        data = panel()
        with self.assertRaises(RuntimeError):
            seat.output(data, False)
        del data["DSI-1"]["y900_dfps"]
        self.assertEqual(seat.output(data, False), (120, False, False))
        data["DSI-1"]["vrr_enabled"] = True
        with self.assertRaises(RuntimeError):
            seat.output(data, False)
        with self.assertRaises(RuntimeError):
            seat.output(data, True)

    def test_pending_or_driver_fault_cannot_look_ready(self):
        with patch.object(seat, "health", side_effect=RuntimeError("bad clock")), \
                patch.object(seat, "message") as ipc:
            with self.assertRaises(RuntimeError):
                seat.ready_state(True)
            ipc.assert_not_called()
        import json
        with patch.object(seat, "health", return_value=1), \
                patch.object(seat, "message", return_value=json.dumps(panel(120, pending=True))), \
                patch.object(seat.time, "monotonic", side_effect=[1.0, 3.0]):
            with self.assertRaises(RuntimeError):
                seat.ready_state(True)

    def test_exit_never_targets_the_packaged_compositor(self):
        with patch.object(seat, "read", return_value="tty1"), \
                patch.object(seat.subprocess, "run") as run:
            with self.assertRaises(RuntimeError):
                seat.message("output", "DSI-1", "vrr", "on")
            run.assert_not_called()

    identity = ("1", "tester", "101", "2", "102")
    folder = Path("private-fixture")

    def test_logind_lag_never_relaxes_the_identity_check(self):
        fields = dict(Name="tester", VTNr="8", Seat="seat0", Remote="no", Service="login",
                      Class="user", Type="wayland", Active="no", Leader="102")
        for leader in ("102", "103"):
            with patch.object(guard, "session", side_effect=[
                    fields, dict(fields, Active="yes", Leader=leader)]), patch.object(guard.time, "sleep"):
                if leader == "102":
                    guard.verify_lab("2", "tester", "102", True)
                else:
                    with self.assertRaisesRegex(RuntimeError, "identity"):
                        guard.verify_lab("2", "tester", "102", True)

    def test_recovery_keeps_an_unrelated_vt_and_changed_owner(self):
        for vt in ("tty2", "tty8"):
            with patch.object(guard, "active", return_value=vt), \
                    patch.object(guard, "check_source"), \
                    patch.object(guard, "require_owner", return_value="other"), \
                    patch.object(guard, "run") as run:
                with self.assertRaises(RuntimeError):
                    guard.back(*self.identity)
                run.assert_not_called()

    def test_recovery_rejects_replacement_login(self):
        with patch.object(guard, "active", return_value="tty8"), \
                patch.object(guard, "seat_sessions", return_value=["1", "3"]), \
                patch.object(guard, "run") as run:
            with self.assertRaisesRegex(RuntimeError, "occupant"):
                guard.back(*self.identity)
            run.assert_not_called()

    def test_activation_fallback_is_limited_to_the_old_session(self):
        vt = ["tty8"]

        def switch(*args, **kwargs):
            if args[0] == "loginctl":
                raise guard.subprocess.TimeoutExpired("loginctl", 2)
            vt[0] = "tty1"

        with patch.object(guard, "active", side_effect=lambda: vt[0]), \
                patch.object(guard, "check_source") as source, \
                patch.object(guard, "session", return_value={"Active": "yes"}), \
                patch.object(guard, "require_owner", return_value="101"), \
                patch.object(guard, "run", side_effect=switch) as run:
            guard.back(*self.identity)
            self.assertEqual(source.call_count, 2)
            self.assertEqual([c.args for c in run.call_args_list],
                             [("loginctl", "activate", "1"), ("chvt", "1")])

    def test_missing_trial_session_never_stops_an_unverified_unit(self):
        with patch.object(guard, "start_user", side_effect=RuntimeError("timeout")), \
                patch.object(guard, "back") as back, patch.object(guard, "run") as run:
            with self.assertRaisesRegex(RuntimeError, "timeout"):
                guard.supervise("1", "tester", "101", "fixed", None, self.folder)
            back.assert_not_called()
            run.assert_not_called()

    def test_no_controlling_terminal_or_system_desktop_environment(self):
        for pid in ("102", "103"):
            with patch.object(guard, "run", side_effect=[None, pid, "1 2"]) as command, \
                    patch.object(guard, "session", return_value={
                        "Name": "tester", "VTNr": "8", "Seat": "seat0",
                        "Remote": "no", "Service": "login", "Class": "user",
                        "Type": "wayland", "Active": "no", "Leader": "102"}), \
                    patch.object(guard, "wait_for"):
                if pid == "103":
                    with self.assertRaisesRegex(RuntimeError, "identity"):
                        guard.start_user(self.folder, "tester", "fixed", "1")
                    continue
                self.assertEqual(guard.start_user(self.folder, "tester", "fixed", "1"),
                                 ("2", "102"))
                args = command.call_args_list[0].args
                for key in ("StandardInput=null", "TimeoutStartSec=7s", "--setenv=XDG_VTNR=8"):
                    self.assertIn(key, args)
                self.assertFalse(any(str(k).startswith(("TTYPath=", "TTYReset=", "--session"))
                                     for k in args))

    def setup_guard(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.vt = "tty1"
        self.markers = {"ready", "visible", "rehearsed"}
        self.actions = []
        self.armed = Mock(exists=lambda: True)
        self.stub = {}

        def activate(*args, **kwargs):
            self.actions.append(args)
            self.vt = "tty8"

        for name in ("run", "back", "start_user", "arm", "ensure_armed", "verify_lab",
                     "require_owner", "check_console", "check_panel", "active", "start_observer",
                     "finish_observer", "watch_rescue", "log"):
            self.stub[name] = stack.enter_context(patch.object(guard, name))
        self.stub["run"].side_effect = activate
        self.stub["back"].side_effect = lambda *args: self.actions.append("back")
        self.stub["start_user"].return_value = ("2", "102")
        self.stub["require_owner"].return_value = "101"
        self.stub["arm"].return_value = self.armed
        self.stub["active"].side_effect = lambda: self.vt
        stack.enter_context(patch.object(Path, "touch"))
        stack.enter_context(patch.object(Path, "unlink"))
        stack.enter_context(patch.object(Path, "exists", lambda p: p.name in self.markers))

    def supervise(self, mode):
        guard.supervise(*self.identity[:3], mode, None, self.folder)

    def test_rehearsal_never_switches_or_launches_graphics(self):
        self.setup_guard()
        self.supervise("rehearse")
        self.stub["arm"].assert_called_once()
        self.armed.unlink.assert_called_once()
        self.stub["start_observer"].assert_not_called()
        self.assertEqual(self.actions, [])
        with patch.object(Path, "mkdir"), patch.object(Path, "exists", return_value=True), \
                patch.object(seat.os, "execve") as execute, \
                patch.object(seat, "read", return_value="tty1"):
            seat.launch("rehearse", self.folder, "/test-qml")
            execute.assert_not_called()

    def test_lost_rehearsal_or_missing_release_never_starts_niri(self):
        for vt, mode in (("tty8", "rehearse"), ("tty8", "fixed")):
            with patch.object(Path, "mkdir"), patch.object(Path, "touch"), \
                    patch.object(Path, "exists", return_value=False), \
                    patch.object(seat.time, "sleep"), patch.object(seat.os, "execve") as execute, \
                    patch.object(seat, "read", return_value=vt):
                with self.assertRaises(RuntimeError):
                    seat.launch(mode, self.folder, "/test-qml")
                execute.assert_not_called()

    def test_locked_console_and_unarmed_rescue_prevent_activation(self):
        self.setup_guard()
        for check in ("check_console", "ensure_armed", "require_owner", "verify_lab"):
            self.stub[check].side_effect = RuntimeError("unsafe")
            with self.assertRaisesRegex(RuntimeError, "unsafe"):
                self.supervise("fixed")
            self.stub[check].side_effect = None
        self.assertEqual(self.actions, [])

    def test_no_card_returns_without_waiting_for_hard_deadline(self):
        self.setup_guard()
        self.markers.clear()
        with patch.object(guard.time, "monotonic", side_effect=[0, 0, 0, 13, 13]):
            with self.assertRaisesRegex(RuntimeError, "card absent"):
                self.supervise("fixed")
        self.assertEqual(self.actions, [("loginctl", "activate", "2"), "back"])

    def test_observer_failure_does_not_prevent_return(self):
        self.setup_guard()
        self.stub["start_observer"].return_value.poll.return_value = None
        self.stub["finish_observer"].side_effect = RuntimeError("failed sample")
        with patch.object(guard.time, "sleep",
                          side_effect=lambda t: self.markers.update(("success", "finished"))):
            with self.assertRaisesRegex(RuntimeError, "failed sample"):
                self.supervise("motion")
        self.assertEqual(self.actions, [("loginctl", "activate", "2"), "back"])

    def test_rescue_exit_stops_graphical_trial(self):
        self.setup_guard()
        self.stub["watch_rescue"].return_value.side_effect = [None, None, RuntimeError("lost")]
        with self.assertRaisesRegex(RuntimeError, "lost"):
            self.supervise("fixed")
        self.assertEqual(self.actions, [("loginctl", "activate", "2"), "back"])

    def test_hard_deadline_returns_even_if_card_hangs(self):
        self.setup_guard()
        with patch.object(guard.time, "monotonic", side_effect=[0, 0, 0, 41]):
            with self.assertRaisesRegex(RuntimeError, "hard deadline"):
                self.supervise("fixed")
        self.assertEqual(self.actions, [("loginctl", "activate", "2"), "back"])

    def test_failed_return_leaves_rescue_armed(self):
        self.setup_guard()
        self.markers.update(("finished", "success"))
        self.stub["back"].side_effect = RuntimeError("handoff failed")
        with self.assertRaisesRegex(RuntimeError, "handoff"):
            self.supervise("fixed")
        self.armed.unlink.assert_not_called()

    def test_independent_rescue_on_exit_and_timeout_except_rehearsal(self):
        for mode, ready in (("fixed", [4]), ("fixed", []), ("rehearse", [4])):
            with patch.object(guard, "ensure_bundle"), patch.object(guard, "log"), \
                    patch.object(guard, "active", return_value="tty8"), \
                    patch.object(guard.os, "pidfd_open", return_value=4, create=True), \
                    patch.object(guard.os, "close"), patch.object(guard, "back") as back, \
                    patch.object(guard.select, "select", return_value=(ready, [], [])), \
                    patch.object(guard.time, "monotonic", side_effect=[0, 49]), \
                    patch.object(Path, "touch"), patch.object(Path, "unlink"), \
                    patch.object(Path, "exists", return_value=True):
                guard.rescue(mode, self.folder.name, "100", *self.identity)
                if mode == "rehearse":
                    back.assert_not_called()
                else:
                    back.assert_called_once_with(*self.identity)

    def test_private_environment_for_every_trial(self):
        for mode in seat.MODES:
            with patch.object(Path, "mkdir"), patch.object(Path, "touch"), \
                    patch.object(Path, "exists", return_value=True), \
                    patch.object(seat.os, "environ", {"DISPLAY": ":0", "NIRI_SOCKET": "old",
                                                     "HOME": "/real", "WAYLAND_DISPLAY": "old"}), \
                    patch.object(seat.os, "execve", side_effect=SystemExit) as execute, \
                    patch.object(seat, "read", return_value="tty8"):
                with self.assertRaises(SystemExit):
                    seat.launch(mode, Path("/private"), "/test-qml")
                env = execute.call_args.args[-1]
                self.assertTrue({"DISPLAY", "WAYLAND_DISPLAY", "NIRI_SOCKET"}.isdisjoint(env))
                self.assertEqual(env["XDG_RUNTIME_DIR"], str(Path("/private/xdg")))
                self.assertEqual(env["HOME"], str(Path("/private/home")))
                self.assertEqual("NIRI_Y900_DFPS" in env, mode in ("touch", "motion", "power"))
                self.assertEqual("NIRI_Y900_TEST_ONLY" in env, mode in ("scale", "portrait-test"))
                self.assertEqual("NIRI_Y900_HALF_LAB" in env,
                                 mode in ("half", "half-power", "portrait", "portrait-selftest"))
                self.assertEqual("NIRI_Y900_STATIC_POWER" in env, mode == "half-power")
                self.assertEqual("NIRI_Y900_PRIVATE_PROBE" in env, mode in ("scale", "portrait-test"))
                self.assertEqual(env.get("NIRI_Y900_PORTRAIT"),
                                 "90" if mode in ("portrait", "portrait-test", "portrait-selftest") else None)
                self.assertEqual("NIRI_Y900_PORTRAIT_FIXTURE" in env, mode == "portrait-selftest")

    def test_portrait_requires_separate_probe(self):
        self.assertNotEqual(guard.receipt("portrait"), guard.receipt("half"))
        self.assertEqual(guard.receipt("portrait"), guard.receipt("portrait-test"))
        self.assertEqual(guard.route_mode("portrait-test"), "scale")
        self.assertEqual(guard.route_mode("portrait"), "half")

    def test_portrait_only_accepts_one_hit_after_presentation(self):
        cases = [(taps, False, False) for taps in [[], [(3, "TARGET")], [(8, "TOUCH")],
                 [(8, "EXIT")], [(5, "TARGET")], [(8, "TARGET"), (8.25, "TARGET")]]]
        cases.extend(([(8, "TARGET")], expected, observed)
                     for expected in (False, True) for observed in (False, True))
        for taps, expected, observed in cases:
            clock = [0.]
            fake = Mock(poll=lambda: None)
            events = seat.queue.SimpleQueue()
            signals = seat.queue.SimpleQueue()
            signals.put("READY")

            def send(*args):
                signals.put("QUEUED")
                signals.put("PRESENTED")

            def advance(dt):
                before = clock[0]
                clock[0] += 0.25
                for at, event in taps:
                    if before < at <= clock[0]:
                        events.put((at, event))
                if before < 7 <= clock[0]:
                    if observed:
                        signals.put("SYNTHETIC")
                    signals.put("CONTACT")
                    signals.put("RESTORING")
                    signals.put("RESTORED")

            with ExitStack() as s:
                s.enter_context(patch.dict(seat.os.environ, NIRI_Y900_PORTRAIT="90"))
                if expected:
                    s.enter_context(patch.dict(seat.os.environ, NIRI_Y900_PORTRAIT_FIXTURE="1"))
                s.enter_context(patch.object(seat, "read", return_value="tty8"))
                s.enter_context(patch.object(seat, "log"))
                s.enter_context(patch.object(seat, "ready_state"))
                s.enter_context(patch.object(Path, "exists", return_value=True))
                s.enter_context(patch.object(Path, "touch"))
                s.enter_context(patch.object(seat.time, "monotonic", lambda: clock[0]))
                s.enter_context(patch.object(seat.time, "sleep", side_effect=advance))
                s.enter_context(patch.object(seat.socket, "AF_UNIX", 1, create=True))
                sock = s.enter_context(patch.object(seat.socket, "socket"))
                sock.return_value.__enter__.return_value.sendto.side_effect = send
                args = fake, events, fake, "half", signals, self.folder
                if taps == [(8, "TARGET")] and expected == observed:
                    self.assertTrue(seat.run_scale(*args))
                else:
                    with self.assertRaises(RuntimeError):
                        seat.run_scale(*args)

    def test_test_only_pass_requires_rendered_success_marker(self):
        for lines, accepted in [
            ("Y900 TEST_ONLY passed for 1920x1280 -> 3840x2560; rendered=true; no flip", True),
            ("Y900 TEST_ONLY passed for 1920x1280 -> 3840x2560; rendered=false; no flip", False),
            ("Y900 TEST_ONLY unavailable or failed: ioctl", False),
            ("", False),
        ]:
            signals = seat.queue.SimpleQueue()
            seat.compositor_events(io.StringIO("Y900_TEST_READY\n"), signals)
            fake = Mock(poll=lambda: None)
            with patch.object(seat, "read", return_value="tty8"), patch.object(seat, "log"), \
                    patch.object(seat, "ready_state"), patch.object(Path, "touch"), \
                    patch.object(Path, "exists", return_value=True), \
                    patch.object(seat.socket, "AF_UNIX", 1, create=True), \
                    patch.object(seat.socket, "socket") as sock, \
                    patch.object(seat.time, "monotonic", side_effect=[0, 4, 4, 4, 4.1, 8]), \
                    patch.object(seat.time, "sleep"):
                send = sock.return_value.__enter__.return_value.sendto
                send.side_effect = lambda *_: seat.compositor_events(io.StringIO(lines), signals)
                args = fake, seat.queue.SimpleQueue(), fake, "scale", signals, self.folder
                if accepted:
                    self.assertTrue(seat.run_scale(*args))
                else:
                    with self.assertRaises(RuntimeError):
                        seat.run_scale(*args)
                send.assert_called_once_with(b"1920x1280", str(self.folder / "xdg/y900-test-once"))

    def test_scaled_flip_needs_native_proof_and_all_markers_in_order(self):
        for ready, observations in [(True, "QUEUED PRESENTED RESTORING RESTORED"),
                                     (False, ""), (True, "REJECTED"),
                                     (True, "QUEUED RESTORED"), (True, "QUEUED PRESENTED UNKNOWN")]:
            fake = Mock(poll=lambda: None)
            signals = seat.queue.SimpleQueue()
            signals.put("READY")

            def send(payload, address):
                self.assertEqual(payload, b"1920x1280")
                for event in observations.split():
                    signals.put(event)

            with patch.object(seat, "read", return_value="tty8"), patch.object(seat, "log"), \
                    patch.object(seat, "ready_state"), patch.object(Path, "touch"), \
                    patch.object(Path, "exists", return_value=ready), \
                    patch.object(seat.time, "monotonic", side_effect=[0, 4, 4, 4, 4.1] if ready
                                 else [0, 4, 4, 7]), \
                    patch.object(seat.socket, "AF_UNIX", 1, create=True), \
                    patch.object(seat.time, "sleep"), patch.object(seat.socket, "socket") as sock:
                sock.return_value.__enter__.return_value.sendto.side_effect = send
                args = fake, seat.queue.SimpleQueue(), fake, "half", signals, self.folder
                if "RESTORING" in observations:
                    self.assertTrue(seat.run_scale(*args))
                else:
                    with self.assertRaises(RuntimeError):
                        seat.run_scale(*args)
                self.assertEqual(sock.call_count, int(ready))

    def test_route_requires_two_buffers_on_one_plane_then_same_native(self):
        native = ("primary", 4)
        guard.verify_route(native, ("primary", 8), True)
        guard.verify_route(native, native, False)
        for actual, half in [(native, True), (("primary", 8), False), (("overlay", 8), True)]:
            with self.assertRaises(RuntimeError):
                guard.verify_route(native, actual, half)

    def simulate(self, *, mode="touch", fault=False, observation=True, toggle=True,
                 stimulus=True, transitions=None):
        clock = [0]
        events = seat.queue.SimpleQueue()
        events.put((0, "READY " + mode))
        requests = []
        waits = []
        fake = Mock(poll=lambda: None)
        if transitions is None:
            transitions = (7, 12.1, 18.1) if mode == "motion" else (7, 13, 16.2)

        def advance(seconds):
            old = clock[0]
            clock[0] += seconds
            if stimulus and mode == "touch" and old < 12 <= clock[0]:
                events.put((12, "PROMPT"))
            if stimulus and mode == "touch" and old < 13.2 <= clock[0]:
                events.put((13.2, "TOUCH"))
            if stimulus and mode == "motion" and old < 12 <= clock[0]:
                events.put((12, "MOTION"))

        def driver():
            if fault and clock[0] > 8:
                raise RuntimeError("fault")
            return (sum(clock[0] >= t for t in transitions) +
                    int(any(c == "off" for t, c in requests))) if toggle else 0

        def ipc(*args):
            requests.append((clock[0], args[-1]))

        def healthy(*args):
            waits.append((clock[0], args))

        self.commands = requests
        self.states = waits
        with patch.object(seat, "message", side_effect=ipc), \
                patch.object(seat, "health", side_effect=driver), \
                patch.object(seat, "read", return_value="tty8"), \
                patch.object(seat, "ready_state", side_effect=healthy), \
                patch.object(Path, "touch"), patch.object(Path, "exists", return_value=observation), \
                patch.object(seat.os, "environ", {"HOME": "/temporary/home"}), \
                patch.object(seat.time, "monotonic", side_effect=lambda: clock[0]), \
                patch.object(seat.time, "sleep", side_effect=advance), \
                patch.object(seat, "log"):
            seat.run_card(fake, events, fake, mode)

    def test_no_interference_while_idle_timer_runs(self):
        # The fourth change depends on an explicit Off, not elapsed time.
        for mode in ("touch", "motion"):
            self.simulate(mode=mode)
            self.assertEqual([c for t, c in self.commands], ["on", "off"])
            self.assertFalse(any(5 < t < 10 for t, args in self.states))
            self.assertFalse(any(10.1 < t < 22.9 for t, args in self.states))

    def test_fixed_control_never_attempts_a_change(self):
        self.simulate(mode="fixed", toggle=False)
        self.assertFalse(self.commands)
        self.assertEqual([args for _, args in self.states], [(False,)])

    def power_trial(self, interrupt, half=False):
        clock = [1.]
        count = [8]
        rates = []
        commands = []
        fake = Mock(poll=lambda: None)
        events = seat.queue.SimpleQueue()
        meter = Mock()
        signals = seat.queue.SimpleQueue()
        signals.put("READY")
        resume = []

        def flip(packet, destination):
            self.assertEqual(packet, b"1920x1280")
            self.assertTrue(destination.endswith("y900-half-once"))
            signals.put("QUEUED")
            signals.put("PRESENTED")
            resume.append(clock[0] + 168)

        def advance(dt):
            clock[0] += dt
            if resume and clock[0] >= resume[0]:
                resume.clear()
                signals.put("RESTORING")
                signals.put("RESTORED")
            if interrupt and clock[0] >= 115:
                events.put((clock[0], "EXIT"))

        def toggle(*args):
            commands.append(args[-1])
            count[0] += 1

        def process(args, **kwargs):
            end = clock[0] + 60
            rates.append(int(args[-3]))
            proc.poll.side_effect = lambda: None if clock[0] < end else 0
            proc.returncode = 0
            proc.stdout.read.return_value = '{"state":{"millihz":120000}}'
            wrapper = Mock()
            wrapper.__enter__ = Mock(return_value=proc)
            wrapper.__exit__ = Mock(return_value=False)
            return wrapper

        proc = Mock()
        with patch.object(seat.time, "monotonic", side_effect=lambda: clock[0]), \
                patch.object(seat.time, "sleep", side_effect=advance), \
                patch.object(seat, "read", return_value="tty8"), patch.object(seat, "log"), \
                patch.object(seat, "health", side_effect=lambda: count[0]), \
                patch.object(seat, "message", side_effect=toggle), patch.object(seat, "ready_state"), \
                patch.object(seat.importlib.util, "spec_from_file_location", return_value=Mock()), \
                patch.object(seat.importlib.util, "module_from_spec", return_value=meter), \
                patch.object(seat.subprocess, "Popen", side_effect=process), \
                patch.object(seat.socket, "AF_UNIX", 1, create=True), \
                patch.object(seat.socket, "socket") as sock, patch.object(Path, "exists", return_value=True), \
                patch.object(Path, "touch"), patch.object(Path, "open") as save:
            if half:
                sock.return_value.__enter__.return_value.sendto.side_effect = flip
                self.assertTrue(seat.run_power(fake, events, fake, self.folder, signals))
                self.assertEqual(rates, [120] * 4)
                self.assertEqual(commands, [])
                self.assertTrue(332 <= clock[0] < 340)
                meter.check_battery.assert_called_once()
            elif interrupt:
                with self.assertRaisesRegex(RuntimeError, "interrupted"):
                    seat.run_power(fake, events, fake, self.folder)
                proc.kill.assert_called_once()
                save.assert_not_called()
                self.assertEqual(commands, ["on"])
            else:
                self.assertTrue(seat.run_power(fake, events, fake, self.folder))
                self.assertEqual(rates, [120, 60, 60, 120])
                self.assertEqual(commands, ["on", "off"])
                self.assertTrue(329 <= clock[0] < 340)
                meter.compare.assert_called_once()

    def test_power_waits_for_each_window_and_returns_to_manual(self):
        self.power_trial(False)

    def test_power_abort_stops_sampler_and_discards_partial_results(self):
        self.power_trial(True)

    def test_static_scale_power_never_changes_refresh(self):
        self.power_trial(False, half=True)

    def test_missing_or_uncorrelated_boost_never_counts_as_success(self):
        for options in (dict(transitions=(7,)), dict(stimulus=False),
                        dict(transitions=(7, 9, 12)), dict(transitions=(7, 13, 13.8)),
                        dict(mode="motion", transitions=(7, 12.1, 15.1))):
            with self.subTest(options=options), self.assertRaises(RuntimeError):
                self.simulate(**options)
            self.assertNotIn("off", [c for _, c in self.commands])

    def test_observer_needs_the_complete_direction_sequence_and_restored_tail(self):
        rates = [120, 60, 120, 60, 120]
        segments = [dict(hz=r, intervals=120, start_ms=0, end_ms=2000) for r in rates]
        good = dict(cadence_and_driver_agree=True, driver_delta=4, anomalies=[], missing=0,
                    unclassified=0, segments=segments, elapsed_ms=26000, crtc_span_ms=26000,
                    changes=[dict(from_hz=a, to_hz=b) for a, b in zip(rates, rates[1:])])
        guard.verify_cadence(good)
        for change in (dict(driver_delta=0), dict(elapsed_ms=7000), dict(segments=segments[:3]),
                       dict(changes=good["changes"][::-1]), dict(cadence_and_driver_agree=False),
                       dict(segments=segments[:-1] + [dict(segments[-1], end_ms=200)])):
            with self.assertRaises(RuntimeError):
                guard.verify_cadence(good | change)

    def test_fault_does_not_trigger_an_off_modeset(self):
        with self.assertRaisesRegex(RuntimeError, "fault"):
            self.simulate(fault=True)
        self.assertEqual([c for t, c in self.commands], ["on"])

    def test_missing_observer_blocks_any_write(self):
        with self.assertRaisesRegex(RuntimeError, "observer"):
            self.simulate(observation=False)
        self.assertFalse(self.commands)

    def test_no_autonomous_downshift_is_an_error(self):
        with self.assertRaisesRegex(RuntimeError, "idle transition"):
            self.simulate(toggle=False)
        self.assertEqual([c for t, c in self.commands], ["on"])


if __name__ == "__main__":
    unittest.main()
