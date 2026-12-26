"""Exercise exclusive-session fail-safes without a DRM device or a seat."""
import importlib.util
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

    def test_recovery_keeps_an_unrelated_vt_and_changed_owner(self):
        for vt in ("tty2", "tty8"):
            with patch.object(guard, "active", return_value=vt), \
                    patch.object(guard, "require_owner", return_value="other"), \
                    patch.object(guard, "run") as run:
                with self.assertRaises(RuntimeError):
                    guard.back("3", "tester", "owner")
                run.assert_not_called()

    def test_activation_fallback_is_limited_to_the_old_session(self):
        with patch.object(guard, "active", side_effect=["tty8", "tty8", "tty1"]), \
                patch.object(guard, "session", return_value={"Active": "yes"}), \
                patch.object(guard, "require_owner", return_value="leader"), \
                patch.object(guard, "run", side_effect=[RuntimeError(), ""]) as run:
            guard.back("1", "tester", "leader")
            self.assertEqual([c.args for c in run.call_args_list],
                             [("loginctl", "activate", "1"), ("chvt", "1")])

    def test_missing_trial_session_returns_control_and_stops_activation(self):
        folder = Mock()
        folder.name = "private-fixture"
        folder.__truediv__ = Mock(return_value=Mock(exists=lambda: False))
        with patch.object(guard, "start_user", side_effect=RuntimeError("timeout")), \
                patch.object(guard, "back") as back, patch.object(guard, "run") as run, \
                patch.object(Path, "unlink"):
            with self.assertRaisesRegex(RuntimeError, "timeout"):
                guard.supervise("1", "tester", "old", "fixed", None, folder)
            back.assert_called_once_with("1", "tester", "old")
            self.assertEqual(run.call_args.args, ("systemctl", "--no-block", "stop", guard.UNIT))

    def test_no_controlling_terminal_or_system_desktop_environment(self):
        folder = Path("private-check")
        with patch.object(guard, "run", side_effect=[None, "1 2"]) as command, \
                patch.object(guard, "session", side_effect=[{"VTNr": "1"}, {
                    "Name": "tester", "VTNr": "8", "Seat": "seat0",
                    "Remote": "no", "Service": "login"}]), patch.object(guard, "wait_for"):
            self.assertEqual(guard.start_user(folder, "tester", "fixed"), "2")
            args = command.call_args_list[0].args
            for key in ("StandardInput=null", "TimeoutStartSec=7s", "--setenv=XDG_VTNR=8"):
                self.assertIn(key, args)
            self.assertFalse(any(str(k).startswith(("TTYPath=", "TTYReset=", "--session"))
                                 for k in args))

    def test_private_environment_for_every_trial(self):
        for mode in seat.MODES:
            with patch.object(Path, "mkdir"), patch.object(Path, "touch"), \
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
                self.assertEqual("NIRI_Y900_DFPS" in env, mode in ("touch", "motion"))
                self.assertEqual("NIRI_Y900_TEST_ONLY" in env, mode == "scale")

    def simulate(self, *, mode="touch", fault=False, observation=True, toggle=True):
        clock = [0]
        events = seat.queue.SimpleQueue()
        events.put((0, "READY " + mode))
        requests = []
        waits = []
        fake = Mock(poll=lambda: None)

        def driver():
            if fault and clock[0] > 8:
                raise RuntimeError("fault")
            return (sum(clock[0] >= t for t in (7, 13, 16.2)) +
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
                patch.object(seat.time, "sleep", side_effect=lambda t: clock.__setitem__(0, clock[0] + t)), \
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
