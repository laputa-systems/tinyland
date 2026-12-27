import contextlib
import importlib.util
import io
import os
import pathlib
import sys
import time
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location("real_apps", pathlib.Path(__file__).with_name("real-apps.py"))
real_apps = importlib.util.module_from_spec(spec)
spec.loader.exec_module(real_apps)


class ReleaseGate(unittest.TestCase):
    def run_gate(self, arguments, result):
        with mock.patch.object(sys, "argv", ["real-apps.py", *arguments]), \
             mock.patch.object(real_apps, "attempt", return_value=result), \
             contextlib.redirect_stdout(io.StringIO()):
            return real_apps.main()

    def test_release_rejects_missing_program(self):
        self.assertEqual(self.run_gate(["--release", "tinyland"], (real_apps.Result.SKIPPED, "missing")), 1)

    def test_quick_probe_allows_missing_program(self):
        self.assertEqual(self.run_gate(["tinyland"], (real_apps.Result.SKIPPED, "missing")), 0)

    def test_release_rejects_failed_step(self):
        self.assertEqual(self.run_gate(["--release", "tinyland"], (real_apps.Result.FAILED, "failure")), 1)

    def test_release_accepts_only_successful_steps(self):
        self.assertEqual(self.run_gate(["--release", "tinyland"], (real_apps.Result.OK, "")), 0)

    def test_missing_program_is_reported_as_skipped(self):
        session = mock.MagicMock()

        def step(_session):
            raise real_apps.Missing("absent-app")

        with mock.patch.object(real_apps, "Session", return_value=session):
            self.assertEqual(real_apps.attempt(step, "tinyland", pathlib.Path(".")),
                             (real_apps.Result.SKIPPED, "(absent-app is not installed)"))
        session.end.assert_called_once()

    def test_failed_tool_is_not_accepted(self):
        session = real_apps.Session.__new__(real_apps.Session)
        session.env = dict(os.environ)

        def run(seconds, until):
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline:
                if until():
                    return True
                time.sleep(0.01)
            return False

        session.run = run
        with self.assertRaisesRegex(real_apps.ToolFailed, "exited 7"):
            session.tool("sh", "-c", "exit 7")


if __name__ == "__main__":
    unittest.main()
