"""Black-box check that backup.sh and install.sh omit derived search table data."""
import os
import pathlib
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SEARCH_TABLES = (
    "joppa.search_revisions",
    "joppa.search_documents",
    "joppa.search_state",
    "joppa.search_pending",
)


class LeanBackup(unittest.TestCase):
    # ac:s28wh1xa
    # test:xn4qrpdr
    def test_backup_and_install_exclude_derived_search_data_only(self):
        for name in ("backup.sh", "install.sh"):
            text = (ROOT / "server" / name).read_text(encoding="utf-8")
            for table in SEARCH_TABLES:
                self.assertIn(f"--exclude-table-data={table}", text, f"{name}: {table}")
                self.assertNotIn(f"--exclude-table={table}", text, f"{name}: {table}")

    # ac:s28wh1xa
    # test:5crckrfa
    def test_backup_script_runs_lean_pg_dump_checks_and_uploads_both_keys(self):
        with tempfile.TemporaryDirectory(prefix="joppa-backup-lean-") as folder:
            root = pathlib.Path(folder)
            bin_dir = root / "bin"
            backup_dir = root / "backups"
            log_file = root / "events.log"
            bin_dir.mkdir()
            script = (ROOT / "server" / "backup.sh").read_text(encoding="utf-8")
            script = script.replace("/var/backups/joppa", str(backup_dir))
            runner = root / "backup.sh"
            runner.write_text(script, encoding="utf-8")
            runner.chmod(0o755)

            stubs = {
                "flock": "",
                "pg_dump": (
                    "for a in sys.argv[1:]:\n"
                    "    if a.startswith('--file='):\n"
                    "        open(a.split('=', 1)[1], 'wb').write(b'LEAN_DUMP')\n"
                ),
                "pg_restore": "",
                "curl": "",
            }
            for tool, extra in stubs.items():
                exe = bin_dir / tool
                exe.write_text(
                    "#!/usr/bin/env python3\n"
                    "import os, sys\n"
                    f"with open({str(log_file)!r}, 'a', encoding='utf-8') as f:\n"
                    f"    f.write({tool!r} + ' ' + ' '.join(sys.argv[1:]) + '\\n')\n"
                    + extra,
                    encoding="utf-8",
                )
                exe.chmod(0o755)

            env = {
                **os.environ,
                "PATH": f"{bin_dir}:{os.environ.get('PATH', '')}",
                "SPACES_BUCKET": "joppa-backups",
                "SPACES_ENDPOINT": "https://fra1.digitaloceanspaces.com",
                "SPACES_REGION": "fra1",
                "AWS_ACCESS_KEY_ID": "test-key",
                "AWS_SECRET_ACCESS_KEY": "test-secret",
            }
            res = subprocess.run([str(runner)], env=env, text=True, capture_output=True)
            self.assertEqual(res.returncode, 0, res.stderr)
            lines = log_file.read_text(encoding="utf-8").splitlines()
            dump_lines = [line for line in lines if line.startswith("pg_dump ")]
            self.assertEqual(len(dump_lines), 1, lines)
            for table in SEARCH_TABLES:
                self.assertIn(f"--exclude-table-data={table}", dump_lines[0])
            curl_lines = [line for line in lines if line.startswith("curl ")]
            self.assertEqual(len(curl_lines), 2, lines)
            self.assertTrue(any("/postgres/latest.dump" in c for c in curl_lines))
            # Temporary dump is removed by EXIT trap.
            leftovers = [p.name for p in backup_dir.iterdir() if p.name != ".backup.lock"]
            self.assertEqual(leftovers, [])


if __name__ == "__main__":
    unittest.main()
