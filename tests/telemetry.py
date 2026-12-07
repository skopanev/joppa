"""Post-deploy telemetry of server/telemetry.sh with fake system commands, without a server."""
import os
import pathlib
import subprocess
import tempfile
import unittest

SOURCE = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = SOURCE / "server/telemetry.sh"

SLOW = """joppa: slow mcp method=POST tool=joppa_search workspace=w actor=a status=200 ms=100
joppa: slow mcp method=POST tool=joppa_search workspace=w actor=a status=200 ms=300
joppa: slow http method=GET path=/api/workspaces/acme/read-key status=200 ms=50
joppa: search indexing waits for the next pass: embedding provider unavailable: operation timed out
joppa: serving on 127.0.0.1:6212"""

FAKES = {
    "nproc": "echo 4",
    "uptime": "echo ' 12:00:00 up 1 day,  load average: 0.50, 0.40, 0.30'",
    "free": "echo 'Mem: 7.8Gi 3.8Gi'; echo 'Swap: 2.0Gi 53Mi'",
    "df": "echo \"df $*\"",
    "du": "echo '8.5G /var/lib/postgresql'; exit ${FAKE_DU_EXIT:-0}",
    "sudo": "echo 'size | 7640 MB'; exit ${FAKE_SUDO_EXIT:-0}",
    "systemctl": "echo active",
    "hostname": "echo joppa-test",
    "journalctl": """echo "$*" >> "$FAKE_LOG"
case "$*" in
  *"-u joppa "*) cat "$FAKE_SLOW" ;;
  *"-u caddy "*) echo '{"level":"warn","msg":"Caddyfile input is not formatted"}' ;;
esac""",
}


class Telemetry(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="joppa-telemetry-test-")
        self.addCleanup(self.tmp.cleanup)
        root = pathlib.Path(self.tmp.name)
        fakes = root / "bin"
        fakes.mkdir()
        for name, body in FAKES.items():
            path = fakes / name
            path.write_text("#!/usr/bin/env bash\n" + body + "\n")
            path.chmod(0o755)
        (root / "slow.log").write_text(SLOW + "\n")
        self.log = root / "journalctl.log"
        self.env = {**os.environ, "PATH": f"{fakes}:{os.environ['PATH']}",
                    "FAKE_SLOW": str(root / "slow.log"), "FAKE_LOG": str(self.log)}

    def run_script(self, **env):
        return subprocess.run(["bash", str(SCRIPT)], capture_output=True, text=True,
                              env={**self.env, **env}, timeout=30)

    def test_both_deploy_scripts_parse(self):
        """[ac:jzo1we2g test:mfp6mdcg] Both deploy scripts parse."""
        for name in ("deploy.sh", "telemetry.sh"):
            result = subprocess.run(["bash", "-n", str(SOURCE / "server" / name)],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, name + result.stderr)

    def test_every_section_and_the_slow_summary_by_tool_and_path(self):
        """[ac:jzo1we2g test:p9s580ln] Every section and the slow summary."""
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        out = result.stdout
        for title in ("CPU and load", "Memory and swap", "Disk and inodes", "Postgres",
                      "Services and backup", "Slow requests in the joppa journal",
                      "Other joppa warnings and errors", "Postgres warnings and errors",
                      "Caddy warnings and errors"):
            self.assertIn("== " + title, out)
        self.assertIn("slow lines: 3", out)
        rows = [line.split() for line in out.splitlines() if "tool=" in line or "path=" in line]
        self.assertEqual(rows[0], ["2", "200", "300", "tool=joppa_search"])
        self.assertEqual(rows[1], ["1", "50", "50", "path=/api/workspaces/*/read-key"])
        self.assertIn("joppa journal: 1 lines", out)
        self.assertIn("operation timed out", out)
        self.assertIn("caddy journal: 1 lines", out)
        self.assertIn("kernel OOM lines: 0", out)
        self.assertIn("Telemetry warnings: 0", out)

    def test_a_failed_diagnostic_warns_and_the_next_sections_still_run(self):
        """[ac:jzo1we2g test:42948k50] A failed diagnostic only warns."""
        result = self.run_script(FAKE_SUDO_EXIT="3", FAKE_DU_EXIT="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        out = result.stdout
        self.assertEqual(out.count("WARNING: sql failed with status 3"), 3)
        self.assertIn("WARNING: du failed with status 1", out)
        self.assertIn("slow lines: 3", out)
        self.assertIn("Telemetry warnings: 4", out)

    def test_the_log_window_is_6_hours_or_the_set_whole_hours(self):
        """[ac:jzo1we2g test:f9rl0p90] The log window in whole hours."""
        for hours, since in (("", "-6h"), ("2", "-2h"), ("2h; rm -rf /", "-6h")):
            self.log.unlink(missing_ok=True)
            result = self.run_script(JOPPA_TELEMETRY_HOURS=hours) if hours else self.run_script()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("logs since " + since, result.stdout)
            calls = self.log.read_text().splitlines()
            self.assertTrue(calls and all("--since " + since + " " in c for c in calls), calls)


if __name__ == "__main__":
    unittest.main()
