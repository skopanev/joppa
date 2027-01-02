"""The server platform as the repository defines it: the host stack, PostgreSQL, Caddy,
systemd, the backup, the install checks and the build. No network and no server."""
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

SOURCE = pathlib.Path(__file__).resolve().parents[1]
SERVER = SOURCE / "server"


def read(name):
    return (SERVER / name).read_text()


def unit(name):
    """The key=value lines of a systemd unit. A repeated key keeps every value."""
    values = {}
    for line in read(name).splitlines():
        if "=" in line and not line.startswith(("#", "[")):
            key, value = line.split("=", 1)
            values.setdefault(key.strip(), []).append(value.strip())
    return values


def validator():
    """The Python check of the private files from server/install.sh."""
    text = read("install.sh")
    match = re.search(r"python3 - \"\$stage/private\" \"\$domain\" <<'PY'\n(.*?)\nPY\n", text, re.S)
    assert match, "install.sh has no private file check"
    return match.group(1)


class PlatformConfig(unittest.TestCase):
    def test_provision_installs_ubuntu_24_04_postgresql_16_pgvector_0_8_6_and_caddy(self):
        text = read("provision.sh")
        self.assertIn("$ID == ubuntu && $VERSION_ID == 24.04", text)
        self.assertIn("postgresql-16 postgresql-server-dev-16", text)
        self.assertIn("pgvector/pgvector/archive/refs/tags/v0.8.6.tar.gz", text)
        self.assertIn("PG_CONFIG=/usr/lib/postgresql/16/bin/pg_config", text)
        self.assertIn("https://dl.cloudsmith.io/public/caddy/stable/", text)
        self.assertIn("apt-get install -y -qq caddy", text)
        for rule in ("ufw allow OpenSSH", "ufw allow 80/tcp", "ufw allow 443/tcp", "ufw --force enable"):
            self.assertIn(rule, text)
        self.assertIn("fallocate -l 2G /swapfile-joppa", text)
        self.assertIn("sh /tmp/joppa-rustup.sh -y --profile minimal", text)

    def test_postgres_uses_the_8_gb_budget_on_loopback(self):
        settings = {}
        for line in read("postgres-8gb.conf").splitlines():
            if line.strip() and not line.startswith("#"):
                key, value = (part.strip() for part in line.split("=", 1))
                settings[key] = value
        self.assertEqual(settings, {
            "listen_addresses": "'127.0.0.1'",
            "max_connections": "100",
            "shared_buffers": "'2GB'",
            "effective_cache_size": "'6GB'",
            "work_mem": "'16MB'",
            "maintenance_work_mem": "'512MB'",
            "autovacuum_work_mem": "'128MB'",
            "max_parallel_workers_per_gather": "2",
            "max_parallel_maintenance_workers": "2",
        })

    def test_caddy_serves_https_and_forwards_to_port_6212(self):
        lines = [line.strip() for line in read("Caddyfile").splitlines()]
        self.assertEqual(lines[0], "{$JOPPA_DOMAIN} {")
        for line in (
            "encode zstd gzip",
            "X-Content-Type-Options nosniff",
            "Referrer-Policy strict-origin-when-cross-origin",
            "X-Frame-Options DENY",
            'Strict-Transport-Security "max-age=31536000"',
            "-Server",
            "reverse_proxy 127.0.0.1:6212 {",
        ):
            self.assertIn(line, lines)

    def test_caddy_holds_a_restart_and_answers_a_longer_stop_with_a_retry(self):
        text = read("Caddyfile")
        lines = [line.strip() for line in text.splitlines()]
        start = lines.index("reverse_proxy 127.0.0.1:6212 {")
        self.assertEqual(lines[start + 1:start + 4], ["lb_try_duration 30s", "lb_try_interval 1s", "}"])
        start = lines.index("handle_errors 502 503 504 {")
        self.assertEqual(lines[start + 1:start + 3],
                         ["header Retry-After 30", "header Content-Type application/json"])
        respond = lines[start + 3]
        self.assertTrue(respond.startswith("respond `") and respond.endswith("` 503"), respond)
        body = json.loads(respond[len("respond `"):-len("` 503")])
        self.assertEqual(body["jsonrpc"], "2.0")
        self.assertIsNone(body["id"])
        self.assertEqual(body["error"]["code"], -32000)
        self.assertEqual(body["error"]["message"], "Maintenance. Try in 30 seconds.")

    def test_service_runs_serve_on_loopback_with_memory_and_task_limits(self):
        values = unit("joppa.service")
        expected = {
            "ExecStart": ["/opt/joppa/bin/joppa serve 6212 127.0.0.1"],
            "User": ["joppa"], "Group": ["joppa"], "WorkingDirectory": ["/var/lib/joppa"],
            "EnvironmentFile": ["/etc/joppa/runtime.env", "-/etc/joppa/storage.env", "-/etc/joppa/search.env", "-/etc/joppa/contract.env"],
            "Environment": ["MALLOC_ARENA_MAX=2"], "Restart": ["on-failure"], "RestartSec": ["3"],
            "MemoryHigh": ["2G"], "MemoryMax": ["3G"], "MemorySwapMax": ["256M"],
            "TasksMax": ["512"],
            "LimitNOFILE": ["8192"],
            "NoNewPrivileges": ["true"],
            "ProtectSystem": ["strict"],
            "ReadWritePaths": ["/var/lib/joppa"],
            "Requires": ["postgresql.service"],
        }
        for key, value in expected.items():
            self.assertEqual(values.get(key), value, key)

    def test_backup_timer_runs_daily_at_03_30_utc(self):
        timer = unit("joppa-backup.timer")
        self.assertEqual(timer["OnCalendar"], ["*-*-* 03:30:00 UTC"])
        self.assertEqual(timer["RandomizedDelaySec"], ["900"])
        self.assertEqual(timer["Persistent"], ["true"])
        service = unit("joppa-backup.service")
        self.assertEqual(service["User"], ["postgres"])
        self.assertEqual(service["Type"], ["oneshot"])
        self.assertEqual(service["EnvironmentFile"], ["/etc/joppa/backup.env", "-/etc/joppa/backup-archive.env"])
        self.assertEqual(service["ExecStart"], ["/opt/joppa/server/backup.sh"])

    def test_backup_uploads_a_verified_custom_dump_with_sigv4(self):
        text = read("backup.sh")
        self.assertIn("pg_dump --format=custom --no-owner --no-acl", text)
        self.assertIn('pg_restore --list "$temporary"', text)
        self.assertIn('--aws-sigv4 "aws:amz:${region}:s3"', text)
        self.assertIn('put "postgres/joppa-$stamp.dump"', text)
        self.assertIn('put "postgres/latest.dump"', text)
        self.assertIn('[[ "$SPACES_ENDPOINT" == https://* ]]', text)
        self.assertIn('[[ "$ARCHIVE_ENDPOINT" == https://* ]]', text)
        self.assertIn("flock -n 9", text)
        self.assertIn("stamp=$(date -u +%Y%m%dT%H%M%SZ)", text)
        # The steps go in this order: dump, check, then the two uploads.
        self.assertLess(text.index("pg_dump"), text.index("pg_restore --list"))
        self.assertLess(text.index("pg_restore --list"), text.index('put "postgres/'))
        # Secondary write-only archive uploads only the unique timestamped dump, never latest.dump.
        archive_block = text[text.index('if [[ -n "${ARCHIVE_BUCKET:-}" ]]; then\n    archive_prefix'):]
        self.assertIn("joppa-$stamp.dump", archive_block)
        self.assertNotIn("latest.dump", archive_block)
        self.assertIn("backup-archive.env", read("deploy.sh"))
        self.assertIn("backup-archive.env", read("install.sh"))

    def test_backup_upload_s3_handles_single_put_and_multipart_with_sigv4(self):
        import http.server
        import threading
        import urllib.parse

        calls = []
        parts = {}
        completed = {}

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_PUT(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length)
                parsed = urllib.parse.urlsplit(self.path)
                query = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
                calls.append(("PUT", parsed.path, query, self.headers.get("Authorization", "")))
                if "partNumber" in query:
                    num = int(query["partNumber"][0])
                    self.assertEqual(query["uploadId"][0], "up+id/1==")
                    parts[num] = body
                    self.send_response(200)
                    self.send_header("ETag", f'"etag-{num}"')
                    self.end_headers()
                else:
                    completed["single"] = body
                    self.send_response(200)
                    self.end_headers()

            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length)
                parsed = urllib.parse.urlsplit(self.path)
                query = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
                calls.append(("POST", parsed.path, query, self.headers.get("Authorization", "")))
                if "uploads" in query:
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(
                        b'<InitiateMultipartUploadResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">'
                        b"<UploadId>up+id/1==</UploadId></InitiateMultipartUploadResult>"
                    )
                else:
                    self.assertEqual(query["uploadId"][0], "up+id/1==")
                    completed["manifest"] = body.decode()
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b"<CompleteMultipartUploadResult/>")

            def log_message(self, *args):
                pass

        Handler.assertEqual = self.assertEqual
        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="joppa-s3-test-") as folder:
                sample = pathlib.Path(folder) / "sample.dump"
                payload = b"0123456789" * 1000  # 10000 bytes
                sample.write_bytes(payload)
                script = (
                    'BACKUP_LIB_ONLY=1 source "$1"\n'
                    'MULTIPART_THRESHOLD=20000 upload_s3 "$2" bkt auto GOOG1K SEC postgres/single.dump "$3"\n'
                    'MULTIPART_THRESHOLD=4096 MULTIPART_PART_BYTES=4096 upload_s3 "$2" bkt auto GOOG1K SEC postgres/multi.dump "$3"\n'
                )
                res = subprocess.run(
                    ["bash", "-euo", "pipefail", "-c", script, "_", str(SERVER / "backup.sh"), f"http://127.0.0.1:{port}", str(sample)],
                    capture_output=True, text=True,
                )
                self.assertEqual(res.returncode, 0, res.stderr)
        finally:
            server.shutdown()
            server.server_close()

        self.assertEqual(completed["single"], payload)
        self.assertEqual(sorted(parts.keys()), [1, 2, 3])
        self.assertEqual(b"".join(parts[i] for i in (1, 2, 3)), payload)
        self.assertIn("<PartNumber>3</PartNumber><ETag>\"etag-3\"</ETag>", completed["manifest"])
        self.assertTrue(all("AWS4-HMAC-SHA256" in auth for _, _, _, auth in calls))

    def test_install_validates_private_config_files(self):
        script = validator()
        domain = "app.example.test"
        token = "t" * 24
        valid = {
            "tokens.json": {token: "owner"},
            "login-users.json": {"owner@example.test": "owner"},
            "google-client.json": {"client_id": "id", "client_secret": "secret",
                                   "redirect_uri": f"https://{domain}/auth/google/callback"},
            "access-rules.json": {"domains": {"example.test": ["product"]}, "emails": {}},
        }
        changes = {
            "short token": ("tokens.json", {"t" * 23: "owner"}),
            "unknown actor": ("login-users.json", {"owner@example.test": "nobody"}),
            "wrong callback": ("google-client.json", dict(valid["google-client.json"], redirect_uri="https://other.test/auth/google/callback")),
            "unknown rule key": ("access-rules.json", {"domains": {}, "teams": {}}),
        }

        def run(files):
            with tempfile.TemporaryDirectory(prefix="joppa-private-") as folder:
                for name, value in files.items():
                    (pathlib.Path(folder) / name).write_text(json.dumps(value))
                return subprocess.run([sys.executable, "-", folder, domain], input=script,
                                      text=True, capture_output=True).returncode

        self.assertEqual(run(valid), 0)
        for case, (name, value) in changes.items():
            with self.subTest(case):
                self.assertNotEqual(run(dict(valid, **{name: value})), 0)

    def test_install_keeps_the_previous_binary_and_checks_health(self):
        text = read("install.sh")
        self.assertIn("cp -p /opt/joppa/bin/joppa /opt/joppa/bin/joppa.previous", text)
        self.assertIn("cargo build --release --locked -j 2", text)
        self.assertIn("/opt/joppa/bin/joppa migrate", text)
        self.assertIn("/opt/joppa/bin/joppa backfill-board", text)
        self.assertIn("for attempt in {1..15}; do", text)
        self.assertIn("curl --fail --silent --max-time 4 http://127.0.0.1:6212/health", text)
        self.assertIn("sleep 2", text)
        self.assertIn("restore_previous || true", text)
        self.assertIn("Refusing to restore over an existing database", text)
        # The new binary replaces the old one only after the service stops, and the
        # projections migrate before the service starts again.
        self.assertLess(text.index("systemctl stop joppa"), text.index("mv /opt/joppa/bin/joppa.next"))
        self.assertLess(text.index("/opt/joppa/bin/joppa migrate"), text.index("systemctl restart joppa\nhealthy"))

    def test_install_grants_update_and_delete_on_the_read_key_table(self):
        """The runtime role regenerates and revokes a read key: it needs UPDATE and DELETE."""
        migration = (SOURCE / "migrations" / "068_workspace_read_keys.sql").read_text()
        self.assertIn("CREATE TABLE IF NOT EXISTS joppa.workspace_read_keys", migration)
        privileges = set()
        for grant in re.findall(r"^GRANT ([A-Z, ]+) ON ([a-z_., ]+) TO joppa_app;$", read("install.sh"), re.M):
            if "joppa.workspace_read_keys" in [t.strip() for t in grant[1].split(",")]:
                privileges |= {p.strip() for p in grant[0].split(",")}
        self.assertTrue({"UPDATE", "DELETE"} <= privileges, privileges)

    def test_install_gives_each_source_file_a_time_after_the_last_build(self):
        text = read("install.sh")
        line = next(l for l in text.splitlines() if l.startswith("find /opt/joppa/src "))
        self.assertLess(text.index("rsync -a"), text.index(line))
        self.assertLess(text.index(line), text.index("cargo build --release"))
        with tempfile.TemporaryDirectory() as root:
            src = pathlib.Path(root, "opt/joppa/src")
            files = {name: src / name for name in ("src/lib.rs", "Cargo.toml", "target/release/joppa")}
            for path in files.values():
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("x")
            commit, build = 1_000_000_000, 1_000_000_600
            for name, path in files.items():
                stamp = build if name.startswith("target/") else commit
                os.utime(path, (stamp, stamp))
            subprocess.run(["bash", "-c", line.replace("/opt/joppa/src", str(src))], check=True)
            binary = files["target/release/joppa"].stat().st_mtime
            self.assertEqual(binary, build)
            for name in ("src/lib.rs", "Cargo.toml"):
                self.assertGreater(files[name].stat().st_mtime, binary, name)

    def test_install_grants_joppa_app_update_and_delete_on_the_read_key_table(self):
        """[ac:03jz22j6] SELECT and INSERT come from the grant on all tables."""
        sql = re.search(r"<<'SQL'\n(.*?)\nSQL\n", read("install.sh"), re.S)
        self.assertTrue(sql, "install.sh has no grant block")
        grants = {}
        for rights, target in re.findall(r"^GRANT ([A-Z, ]+) ON (.+) TO joppa_app;$", sql.group(1), re.M):
            for table in target.split(","):
                grants.setdefault(table.strip(), set()).update(r.strip() for r in rights.split(","))
        self.assertLessEqual({"UPDATE", "DELETE"}, grants.get("joppa.workspace_read_keys", set()))
        self.assertLessEqual({"UPDATE", "DELETE"}, grants.get("joppa.workspace_write_keys", set()))
        self.assertLessEqual({"SELECT", "INSERT"}, grants.get("ALL TABLES IN SCHEMA joppa", set()))

    def test_the_binary_is_rust_2024_axum_0_8_with_embedded_markdown_libraries(self):
        cargo = (SOURCE / "Cargo.toml").read_text()
        for line in ('edition = "2024"', 'rust-version = "1.90"', 'axum = "0.8"', 'deadpool-postgres = "0.15"',
                     'tokio-postgres = "0.7"', 'reqwest = { version = "0.13"'):
            self.assertIn(line, cargo)
        self.assertRegex(cargo, r'\ntokio = \{ version = "1"')
        vendor = SOURCE / "src" / "vendor"
        self.assertIn("marked v18.4.5", (vendor / "marked.umd.js").read_text()[:200])
        self.assertIn("DOMPurify 3.5.3", (vendor / "purify.min.js").read_text()[:200])
        routes = (SOURCE / "src" / "web_server.rs").read_text()
        self.assertIn('include_str!("vendor/marked.umd.js")', routes)
        self.assertIn('include_str!("vendor/purify.min.js")', routes)


if __name__ == "__main__":
    unittest.main()
