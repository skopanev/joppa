"""Deployment packaging and failure cleanup, without a server or real secrets."""
import json
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest

SOURCE = pathlib.Path(__file__).resolve().parents[1]


class Deployment(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="joppa-deploy-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        self.repo = self.root / "repo"
        (self.repo / "server").mkdir(parents=True)
        shutil.copy(SOURCE / "server/deploy.sh", self.repo / "server/deploy.sh")
        shutil.copy(SOURCE / "server/telemetry.sh", self.repo / "server/telemetry.sh")
        self.git("init", "-q")
        self.git("add", ".")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.test", "commit", "-qm", "fixture")
        self.config = self.root / "private config"
        self.config.mkdir()
        for name in ("tokens.json", "login-users.json", "google-client.json", "access-rules.json", "backup.env", "storage.env", "search.env", "unrelated-secret"):
            (self.config / name).write_text("test-only-value")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "ssh.log"
        ssh = self.bin / "ssh"
        ssh.write_text('''#!/usr/bin/env python3
import io, json, os, pathlib, subprocess, sys, tarfile
cmd = sys.argv[-1]
with open(os.environ['TEST_LOG'], 'a') as f: f.write(json.dumps(cmd)+'\\n')
if 'mktemp -d' in cmd:
    print('/root/joppa-deploy.TEST1234')
elif cmd.startswith('tar -xzf -'):
    with tarfile.open(fileobj=sys.stdin.buffer, mode='r|gz') as archive:
        names = []
        for entry in archive:
            names.append(entry.name)
            if entry.name == './source.tar' and os.environ.get('TEST_MOVE_HEAD'):
                with tarfile.open(fileobj=io.BytesIO(archive.extractfile(entry).read())) as source:
                    pathlib.Path(os.environ['TEST_PACKED_MARKER']).write_bytes(source.extractfile('commit-marker').read())
    pathlib.Path(os.environ['TEST_CONTENTS']).write_text(json.dumps(names))
elif cmd == 'bash -s':
    print('telemetry: ' + sys.stdin.readline().strip())
    sys.exit(int(os.environ.get('TEST_TELEMETRY_EXIT', '0')))
elif 'install.sh' in cmd:
    if os.environ.get('TEST_MOVE_HEAD'):
        subprocess.run(['git', '-C', os.environ['TEST_REPO'], 'checkout', '--detach', os.environ['TEST_MOVE_HEAD']], check=True, capture_output=True)
    sys.exit(int(os.environ.get('TEST_INSTALL_EXIT', '0')))
''')
        ssh.chmod(0o755)
        curl = self.bin / "curl"
        curl.write_text('#!/bin/sh\nprintf \'{"ok":true}\\n\'\n')
        curl.chmod(0o755)
        self.env = {**os.environ, "PATH": str(self.bin) + ":" + os.environ["PATH"],
                    "TEST_LOG": str(self.log), "TEST_CONTENTS": str(self.root / "contents.json")}

    def git(self, *args):
        return subprocess.run(["git", "-C", str(self.repo), *args], check=True, capture_output=True)

    def deploy(self, target="root@server.example", **extra):
        return subprocess.run(["bash", str(self.repo / "server/deploy.sh"), target,
                               "app.example.test", str(self.config)], env={**self.env, **extra},
                              text=True, capture_output=True)

    def test_only_whitelisted_private_files_are_transferred(self):
        result = self.deploy()
        self.assertEqual(result.returncode, 0, result.stderr)
        names = json.loads((self.root / "contents.json").read_text())
        self.assertNotIn("./private/unrelated-secret", names)
        self.assertIn("./private/backup.env", names)
        self.assertIn("./private/search.env", names)
        self.assertIn("./private/access-rules.json", names)
        self.assertIn("./source.tar", names)
        self.assertIn("rm -rf -- '/root/joppa-deploy.TEST1234'", self.log.read_text())
        self.assertNotIn("test-only-value", result.stdout + result.stderr)

    def test_remote_failure_is_reported_and_staging_removed(self):
        result = self.deploy(TEST_INSTALL_EXIT="23")
        self.assertEqual(result.returncode, 23)
        self.assertNotIn("Deployed", result.stdout)
        self.assertIn("rm -rf -- '/root/joppa-deploy.TEST1234'", self.log.read_text())

    def test_a_failed_telemetry_warns_and_keeps_the_healthy_deploy(self):
        """[ac:jzo1we2g test:smmfudkb] The telemetry of the shipped commit runs after the health check."""
        result = self.deploy(TEST_TELEMETRY_EXIT="5")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertLess(result.stdout.index("Deployed"), result.stdout.index("telemetry: #!/usr/bin/env bash"))
        self.assertIn("WARNING: the post-deploy telemetry failed. The deployed service stays.", result.stderr)

    def test_dirty_checkout_is_rejected_before_connecting(self):
        """[ac:release-commit-integrity-ac1] Reject a dirty release checkout."""
        (self.repo / "private-data").write_text("must not ship")
        result = self.deploy()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.log.exists())

    def test_head_change_cannot_change_the_packaged_or_reported_commit(self):
        """[ac:release-commit-integrity-ac3] Keep the selected commit during concurrent work."""
        marker = self.repo / 'commit-marker'
        marker.write_text('selected commit')
        self.git('add', '.')
        self.git('-c', 'user.name=Test', '-c', 'user.email=test@example.test', 'commit', '-qm', 'selected')
        selected = self.git('rev-parse', 'HEAD').stdout.decode().strip()
        short = self.git('rev-parse', '--short', selected).stdout.decode().strip()
        marker.write_text('another commit')
        self.git('add', '.')
        self.git('-c', 'user.name=Test', '-c', 'user.email=test@example.test', 'commit', '-qm', 'another')
        changed = self.git('rev-parse', 'HEAD').stdout.decode().strip()
        self.git('checkout', '--detach', selected)
        packed = self.root / 'packed-marker'
        result = self.deploy(TEST_MOVE_HEAD=changed, TEST_REPO=str(self.repo), TEST_PACKED_MARKER=str(packed))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(packed.read_text(), 'selected commit')
        self.assertIn('Deployed ' + short + ' at ', result.stdout)
        self.assertEqual(self.git('rev-parse', 'HEAD').stdout.decode().strip(), changed)

    def test_ssh_option_injection_is_rejected(self):
        result = self.deploy(target="-oProxyCommand=unexpected")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.log.exists())

    def test_environment_configuration(self):
        env = {**self.env, "JOPPA_DEPLOY_HOST": "root@server.example",
               "JOPPA_DOMAIN": "app.example.test", "JOPPA_CONFIG_DIR": str(self.config)}
        result = subprocess.run(["bash", str(self.repo / "server/deploy.sh")],
                                env=env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_installer_stops_traffic_before_migration_and_recovers_failures(self):
        """Execute the service handover with successful and failed database commands."""
        installer = (SOURCE / 'server/install.sh').read_text()
        start = installer.index('if systemctl is-active --quiet joppa; then')
        end = installer.index('healthy=false', start)
        events = self.root / 'handover-events'
        runtime = self.root / 'runtime.env'
        runtime.write_text('JOPPA_DATABASE_URL=test-only\n')
        for tool in ('systemctl', 'runuser'):
            executable = self.bin / tool
            executable.write_text('''#!/usr/bin/env python3
import os, pathlib, sys
args = sys.argv[1:]
action = ' '.join(args)
if sys.argv[0].endswith('runuser'):
    action = 'migrate' if args[-1] == 'migrate' else 'grants'
    if action == 'grants': sys.stdin.read()
with open(os.environ['HANDOVER_EVENTS'], 'a') as stream: stream.write(action+'\\n')
sys.exit(1 if action == os.environ.get('HANDOVER_FAIL') else 0)
''')
            executable.chmod(0o755)
        previous = self.bin / 'joppa.previous'
        previous.write_text('#!/bin/sh\nexit 0\n')
        previous.chmod(0o755)
        script = installer[start:end].replace('/opt/joppa/bin', str(self.bin))
        script = script.replace('/etc/joppa/runtime.env', str(runtime))
        for failure in ('', 'migrate', 'grants'):
            with self.subTest(failure=failure):
                events.write_text('')
                previous.write_text('#!/bin/sh\nexit 0\n')
                previous.chmod(0o755)
                (self.bin / 'joppa.next').write_text('fixture release')
                result = subprocess.run(['bash', '-c', 'set -euo pipefail\n'+script],
                    env={**self.env, 'HANDOVER_EVENTS': str(events), 'HANDOVER_FAIL': failure},
                    text=True, capture_output=True)
                self.assertEqual(result.returncode, 1 if failure else 0, result.stderr)
                order = events.read_text().splitlines()
                self.assertLess(order.index('stop joppa'), order.index('migrate'))
                if failure != 'migrate':
                    self.assertLess(order.index('migrate'), order.index('grants'))
                    self.assertLess(order.index('grants'), order.index('restart joppa'))
                else:
                    self.assertNotIn('grants', order)
                self.assertEqual(order.count('migrate'), 1)
                self.assertEqual(order.count('restart joppa'), 1)

    def test_installer_sends_the_read_key_table_grant_to_psql(self):
        """[ac:03jz22j6] Grant joppa_app UPDATE and DELETE on joppa.workspace_read_keys."""
        installer = (SOURCE / 'server/install.sh').read_text()
        start = installer.index('if systemctl is-active --quiet joppa; then')
        script = installer[start:installer.index('healthy=false', start)].replace('/opt/joppa/bin', str(self.bin))
        sent = self.root / 'grants.sql'
        for tool, body in (('systemctl', ''), ('runuser', "if 'psql' in sys.argv: open(os.environ['GRANTS'], 'w').write(sys.stdin.read())")):
            (self.bin / tool).write_text('#!/usr/bin/env python3\nimport os, sys\n' + body + '\n')
            (self.bin / tool).chmod(0o755)
        (self.bin / 'joppa.next').write_text('fixture release')
        result = subprocess.run(['bash', '-c', 'set -euo pipefail\n' + script], env={**self.env, 'GRANTS': str(sent)},
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        rights = set()
        for line in sent.read_text().splitlines():
            match = re.match(r'GRANT ([A-Z, ]+) ON (.+) TO joppa_app;$', line)
            if match and 'joppa.workspace_read_keys' in [t.strip() for t in match.group(2).split(',')]:
                rights.update(r.strip() for r in match.group(1).split(','))
        self.assertLessEqual({'UPDATE', 'DELETE'}, rights)
        self.assertIn('GRANT SELECT, INSERT ON ALL TABLES IN SCHEMA joppa TO joppa_app;', sent.read_text())

    def test_installer_dumps_the_database_before_the_stop(self):
        """[ac:9jjb6xjt] Keep a checked dump and a Spaces backup before the migration."""
        installer = (SOURCE / 'server/install.sh').read_text()
        start = installer.index('# Keep a dump of the database before each migration.')
        end = installer.index('if systemctl is-active --quiet joppa; then', start)
        events, state = self.root / 'dump-events', self.root / 'var-lib-joppa'
        state.mkdir()
        backup_env = self.root / 'backup.env'
        for tool, body in (('runuser', 'print("DUMP", end="")'), ('pg_restore', ''), ('systemctl', '')):
            executable = self.bin / tool
            executable.write_text(f'''#!/usr/bin/env python3
import os, sys
action = '{tool} ' + ' '.join(sys.argv[1:])
with open(os.environ['DUMP_EVENTS'], 'a') as stream: stream.write(action+'\\n')
if os.environ.get('DUMP_FAIL') and os.environ['DUMP_FAIL'] in action: sys.exit(1)
{body}
''')
            executable.chmod(0o755)
        script = installer[start:end].replace('/var/lib/joppa', str(state))
        script = script.replace('/etc/joppa/backup.env', str(backup_env))
        dump = state / 'joppa.pre-deploy.dump'
        for failure, configured in (('', True), ('', False), ('pg_dump', True), ('joppa-backup', True)):
            with self.subTest(failure=failure, configured=configured):
                events.write_text('')
                dump.write_text('OLD')
                backup_env.unlink(missing_ok=True)
                if configured:
                    backup_env.write_text('test-only-value')
                result = subprocess.run(['bash', '-c', 'set -euo pipefail\numask 077\n'+script],
                    env={**self.env, 'DUMP_EVENTS': str(events), 'DUMP_FAIL': failure},
                    text=True, capture_output=True)
                order = [line.split()[0] + ' ' + line.split()[1] for line in events.read_text().splitlines()]
                self.assertEqual(sorted(p.name for p in state.iterdir()), ['joppa.pre-deploy.dump'])
                if failure == 'pg_dump':
                    self.assertEqual((result.returncode, dump.read_text(), order), (1, 'OLD', ['runuser -u']))
                    continue
                self.assertEqual(dump.read_text(), 'DUMP')
                self.assertEqual(dump.stat().st_mode & 0o777, 0o600)
                started = ['systemctl daemon-reload', 'systemctl start'] if configured else []
                self.assertEqual(order, ['runuser -u', 'pg_restore --list'] + started)
                self.assertEqual(result.returncode, 1 if failure else 0, result.stderr)
                self.assertIn('pg_dump --format=custom --exclude-table-data=joppa.search_revisions --exclude-table-data=joppa.search_documents --exclude-table-data=joppa.search_state --exclude-table-data=joppa.search_pending joppa', events.read_text())


if __name__ == "__main__":
    unittest.main()
