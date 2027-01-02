#!/usr/bin/env bash
# Invoked by deploy.sh as root; arguments contain no credentials.
set -euo pipefail
umask 077
[[ $EUID == 0 && $# == 2 ]] || { echo 'Run via server/deploy.sh as root' >&2; exit 2; }
domain=$1 stage=$2
[[ "$domain" =~ ^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$ && "$domain" == *.* ]] || exit 2
source_dir="$stage/source"
exec 9>/run/lock/joppa-deploy.lock
flock -n 9 || { echo 'Another deployment is running' >&2; exit 1; }
# Reject invalid private inputs before changing services; never print their content.
python3 - "$stage/private" "$domain" <<'PY'
import json, pathlib, sys
p = pathlib.Path(sys.argv[1])
try:
    tokens = json.loads((p / 'tokens.json').read_text())
    users = json.loads((p / 'login-users.json').read_text())
    assert isinstance(tokens, dict) and tokens
    assert all(isinstance(k, str) and len(k) >= 24 and isinstance(v, str) and v for k, v in tokens.items())
    assert isinstance(users, dict) and users
    assert all(isinstance(k, str) and '@' in k and v in tokens.values() for k, v in users.items())
    google = p / 'google-client.json'
    if google.exists():
        client = json.loads(google.read_text())
        assert client['client_id'] and client['client_secret']
        assert client['redirect_uri'] == f'https://{sys.argv[2]}/auth/google/callback'
    policy = p / 'access-rules.json'
    if policy.exists():
        rules = json.loads(policy.read_text())
        assert isinstance(rules, dict) and not (set(rules) - {'domains', 'emails'})
        for kind in ('domains', 'emails'):
            assert isinstance(rules.get(kind, {}), dict)
            for name, workspaces in rules.get(kind, {}).items():
                assert name == name.strip().lower() and isinstance(workspaces, list)
                assert all(isinstance(w, str) and w and len(w) <= 120 and all(c.isascii() and (c.isalnum() or c in '-_.') for c in w) for w in workspaces)
except Exception:
    sys.exit('Invalid private login configuration or Google callback URL')
PY
if [[ ! -x /root/.cargo/bin/cargo || ! -f /usr/share/postgresql/16/extension/vector.control || ! -d /etc/joppa ]] || ! command -v caddy >/dev/null; then
    bash "$source_dir/server/provision.sh"
fi
rsync -a --delete --exclude target/ "$source_dir/" /opt/joppa/src/
# git archive gives each file the time of its commit. That time can come before the last
# build, and then cargo keeps the old binary. A new time makes cargo compile this source.
find /opt/joppa/src -path /opt/joppa/src/target -prune -o -type f -exec touch {} +
cd /opt/joppa/src
/root/.cargo/bin/cargo build --release --locked -j 2
install -m 644 server/postgres-8gb.conf /etc/postgresql/16/main/conf.d/joppa.conf
systemctl enable --now postgresql
systemctl reload postgresql
if [[ $(runuser -u postgres -- psql -X -Atqc 'SELECT count(*) FROM pg_settings WHERE pending_restart') != 0 ]]; then
    systemctl restart postgresql
fi
db_exists=$(runuser -u postgres -- psql -X -Atqc "SELECT 1 FROM pg_database WHERE datname='joppa'")
if [[ -f "$stage/initial.dump" && "$db_exists" == 1 ]]; then
    echo 'Refusing to restore over an existing database. Omit INITIAL_DUMP for updates.' >&2
    exit 1
fi
if [[ "$db_exists" != 1 ]]; then
    runuser -u postgres -- createdb joppa
    if [[ -f "$stage/initial.dump" ]]; then
        runuser -u postgres -- pg_restore --exit-on-error --single-transaction --no-owner --no-acl -d joppa < "$stage/initial.dump"
        rm -f "$stage/initial.dump"
    fi
fi
# Generate a database password only once and keep it out of argv, logs and Git.
python3 - <<'PY'
import os, pathlib, secrets, subprocess
config = pathlib.Path('/etc/joppa/runtime.env')
if not config.exists():
    password = secrets.token_hex(32)
    sql = "CREATE ROLE joppa_app LOGIN PASSWORD '" + password + "' NOSUPERUSER NOCREATEDB NOCREATEROLE;"
    result = subprocess.run(['runuser','-u','postgres','--','psql','-X','-v','ON_ERROR_STOP=1','-d','joppa'], input=sql, text=True, capture_output=True)
    if result.returncode:
        raise SystemExit('Database role setup failed; runtime configuration was not changed.')
    with os.fdopen(os.open(config, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o640), 'w') as f:
        f.write('JOPPA_DATABASE_URL=postgresql://joppa_app:'+password+'@127.0.0.1:5432/joppa\nJOPPA_TOKENS_FILE=/etc/joppa/tokens.json\nJOPPA_LOGIN_USERS_FILE=/etc/joppa/login-users.json\n')
PY
for name in tokens.json login-users.json google-client.json access-rules.json; do
    [[ ! -f "$stage/private/$name" ]] || install -m 640 -o root -g joppa "$stage/private/$name" "/etc/joppa/$name"
done
for name in backup.env backup-archive.env storage.env search.env; do
    [[ ! -f "$stage/private/$name" ]] || install -m 600 -o root -g root "$stage/private/$name" "/etc/joppa/$name"
done
if [[ -f /etc/joppa/google-client.json ]] && ! grep -q '^JOPPA_GOOGLE_CLIENT_FILE=' /etc/joppa/runtime.env; then
    printf 'JOPPA_GOOGLE_CLIENT_FILE=/etc/joppa/google-client.json\n' >> /etc/joppa/runtime.env
fi
if [[ -f /etc/joppa/access-rules.json ]] && ! grep -q '^JOPPA_ACCESS_RULES_FILE=' /etc/joppa/runtime.env; then
    printf 'JOPPA_ACCESS_RULES_FILE=/etc/joppa/access-rules.json\n' >> /etc/joppa/runtime.env
fi
chown root:joppa /etc/joppa/runtime.env
chmod 640 /etc/joppa/runtime.env
install -m 644 server/joppa.service /etc/systemd/system/joppa.service
install -m 755 server/backup.sh /opt/joppa/server/backup.sh
install -m 644 server/joppa-backup.service server/joppa-backup.timer /etc/systemd/system/
if [[ -f /opt/joppa/bin/joppa ]]; then
    cp -p /opt/joppa/bin/joppa /opt/joppa/bin/joppa.previous
fi
install -m 755 target/release/joppa /opt/joppa/bin/joppa.next
# Keep a dump of the database before each migration. A failed dump stops the deploy while
# the old service still runs. A new dump replaces the last one only after pg_restore reads it.
pre_deploy=/var/lib/joppa/joppa.pre-deploy.dump
partial=$(mktemp "$pre_deploy.XXXXXX")
if ! runuser -u postgres -- pg_dump --format=custom \
     --exclude-table-data=joppa.search_revisions \
     --exclude-table-data=joppa.search_documents \
     --exclude-table-data=joppa.search_state \
     --exclude-table-data=joppa.search_pending \
     joppa > "$partial" || \
   ! pg_restore --list "$partial" >/dev/null; then
    rm -f "$partial"
    echo 'Pre-deploy database dump failed; the old version still runs.' >&2
    exit 1
fi
chmod 600 "$partial"
mv "$partial" "$pre_deploy"
if [[ -f /etc/joppa/backup.env ]]; then
    systemctl daemon-reload
    if ! systemctl start joppa-backup.service; then
        echo 'Pre-deploy Spaces backup failed; the old version still runs.' >&2
        exit 1
    fi
fi
if systemctl is-active --quiet joppa; then
    systemctl stop joppa
fi
mv /opt/joppa/bin/joppa.next /opt/joppa/bin/joppa
systemctl daemon-reload
systemctl enable joppa
restore_previous() {
    [[ -f /opt/joppa/bin/joppa.previous ]] || return 1
    # The previous binary rebuilds only a projection that is not its own version. A failed
    # migration rolls back, so the previous binary keeps its projection and starts. A full
    # journal replay is not a condition: the previous binary served this journal without one.
    if ! (set -a; source /etc/joppa/runtime.env; set +a; /opt/joppa/bin/joppa.previous backfill-board); then
        echo 'The previous binary cannot rebuild the current projection. Inspect journalctl -u joppa.' >&2
        return 1
    fi
    mv /opt/joppa/bin/joppa.previous /opt/joppa/bin/joppa
    systemctl restart joppa
}
# Build the new projections once while both application versions are stopped.
# Keep this operation outside the service memory limit and health timeout.
if ! runuser -u postgres -- env 'JOPPA_DATABASE_URL=postgresql:///joppa?host=/var/run/postgresql' /opt/joppa/bin/joppa migrate || \
   ! runuser -u postgres -- env 'JOPPA_DATABASE_URL=postgresql:///joppa?host=/var/run/postgresql' /opt/joppa/bin/joppa backfill-board; then
    restore_previous || true
    echo 'Projection migration failed. Restored the previous version if compatible.' >&2
    exit 1
fi
if ! runuser -u postgres -- psql -X -v ON_ERROR_STOP=1 -d joppa <<'SQL'
GRANT CONNECT ON DATABASE joppa TO joppa_app;
GRANT USAGE ON SCHEMA joppa TO joppa_app;
GRANT SELECT, INSERT ON ALL TABLES IN SCHEMA joppa TO joppa_app;
GRANT UPDATE, DELETE ON joppa.search_documents, joppa.search_state, joppa.search_revisions TO joppa_app;
GRANT UPDATE ON joppa.board_cache, joppa.objects, joppa.state_revisions TO joppa_app;
GRANT UPDATE, DELETE ON joppa.state_entries TO joppa_app;
GRANT UPDATE(display_name, hosted_domain) ON joppa.google_identities TO joppa_app;
GRANT DELETE ON joppa.object_links TO joppa_app;
GRANT DELETE ON joppa.email_grants, joppa.domain_grants TO joppa_app;
GRANT UPDATE(role) ON joppa.email_grants TO joppa_app;
GRANT UPDATE, DELETE ON joppa.workspace_read_keys, joppa.workspace_write_keys TO joppa_app;
GRANT UPDATE, DELETE ON joppa.search_pending TO joppa_app;
GRANT UPDATE, DELETE ON joppa.field_changes TO joppa_app;
GRANT UPDATE, DELETE ON joppa.mcp_session_contracts TO joppa_app;
GRANT UPDATE(document) ON joppa.object_revisions TO joppa_app;
GRANT EXECUTE ON FUNCTION joppa.purge_workspace(text) TO joppa_app;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA joppa TO joppa_app;
SQL
then
    restore_previous || true
    echo 'Database grants failed. Restored the previous version if compatible.' >&2
    exit 1
fi
systemctl restart joppa
healthy=false
for attempt in {1..15}; do
    if curl --fail --silent --max-time 4 http://127.0.0.1:6212/health >/dev/null; then
        healthy=true; break
    fi
    sleep 2
done
if [[ "$healthy" != true ]]; then
    systemctl stop joppa
    restore_previous || true
    echo 'Health check failed; previous binary restored if available. Inspect journalctl -u joppa.' >&2
    exit 1
fi
export JOPPA_DOMAIN="$domain"
caddy validate --config server/Caddyfile --adapter caddyfile
install -d -m 755 /etc/systemd/system/caddy.service.d
printf '[Service]\nEnvironment=JOPPA_DOMAIN=%s\n' "$domain" > /etc/systemd/system/caddy.service.d/joppa.conf
install -m 644 server/Caddyfile /etc/caddy/Caddyfile
systemctl daemon-reload
systemctl enable caddy
systemctl restart caddy
if [[ -f /etc/joppa/backup.env ]]; then
    systemctl enable --now joppa-backup.timer
fi
if [[ ! -f /etc/joppa/google-client.json ]]; then
    echo 'Site is running; Google sign-in needs private google-client.json. Add it and rerun deploy.'
fi
echo 'Application health passed; HTTPS proxy and configured backup timer started.'
