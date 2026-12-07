#!/usr/bin/env bash
# Read-only telemetry of the Joppa server. server/deploy.sh sends this script to the server
# as "bash -s" after the health check passes. Each section prints a warning on a failure and
# the script goes on, so a failed diagnostic never changes the deployed service.
# JOPPA_TELEMETRY_HOURS sets the log window in hours, default 6.
set -uo pipefail
export LC_ALL=C
hours=${JOPPA_TELEMETRY_HOURS:-6}
[[ $hours =~ ^[0-9]+$ ]] || hours=6
since="-${hours}h"
cutoff=$(date -u -d "$hours hours ago" '+%F %T' 2>/dev/null || echo 0)
warnings=0

section() { printf '\n== %s ==\n' "$1"; }

# Run one diagnostic command. A failure adds a warning and does not stop the script.
run() {
    "$@" 2>&1
    local status=$?
    if ((status != 0)); then
        warnings=$((warnings + 1))
        printf 'WARNING: %s failed with status %d\n' "$1" "$status"
    fi
}

# One read-only query of the joppa database, with a time limit of 5 seconds.
sql() {
    sudo -u postgres psql -d joppa -qtA -F ' | ' -v ON_ERROR_STOP=1 \
        -c "SET statement_timeout = '5s'" -c "$1"
}

# The lines of one unit journal in the window, without metadata.
journal() { journalctl -u "$1" --since "$since" -o cat --no-pager; }

# Count the lines on stdin that match the pattern $2, then print the last 10, at most 200
# characters each. $1 names the source of the lines.
problems() {
    local lines
    lines=$(grep -iE "$2" || true)
    printf '%s: %d lines\n' "$1" "$(grep -c . <<<"$lines" || true)"
    [[ -z $lines ]] || tail -n 10 <<<"$lines" | cut -c1-200
}

# The slow request lines of the joppa journal: count, average ms and max ms for each MCP
# tool or HTTP path, the largest count first. A workspace name in a path becomes *.
slow_summary() {
    awk '/joppa: slow / {
        key = ""; ms = 0
        for (i = 1; i <= NF; i++) {
            if ($i ~ /^tool=/) key = $i
            else if ($i ~ /^path=/ && key == "") {
                key = $i
                sub(/\/api\/workspaces\/[^\/]+/, "/api/workspaces/*", key)
            }
            else if ($i ~ /^ms=/) ms = substr($i, 4) + 0
        }
        n[key]++; sum[key] += ms; if (ms > max[key]) max[key] = ms; total++
    }
    END {
        printf "slow lines: %d\n", total
        for (k in n) printf "%7d %9.0f %9d  %s\n", n[k], sum[k] / n[k], max[k], k | "sort -k1,1nr | head -n 10"
    }'
}

printf 'Joppa telemetry of %s at %s, logs since %s\n' "$(hostname)" "$(date -u +%FT%TZ)" "$since"

section 'CPU and load'
run nproc
run uptime

section 'Memory and swap'
run free -h

section 'Disk and inodes'
run df -h /
run df -i /
run du -sh /var/lib/postgresql /var/lib/joppa /var/log/journal

section 'Postgres'
run sql "SELECT 'size', pg_size_pretty(pg_database_size('joppa'))"
run sql "SELECT 'connections', count(*), 'active', count(*) FILTER (WHERE state = 'active') FROM pg_stat_activity WHERE datname = 'joppa'"
run sql "SELECT c.relname, pg_size_pretty(pg_total_relation_size(c.oid)) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'r' AND n.nspname = 'joppa' ORDER BY pg_total_relation_size(c.oid) DESC LIMIT 5"

section 'Services and backup'
for unit in joppa caddy postgresql joppa-backup.timer; do
    printf '%s: %s\n' "$unit" "$(systemctl is-active "$unit" 2>&1)"
done
run systemctl show joppa-backup.service -p Result -p ExecMainStatus -p ActiveExitTimestamp
oom=$(journalctl -k --since "$since" --no-pager 2>&1 | grep -ciE 'out of memory|oom-kill|killed process')
printf 'kernel OOM lines: %d\n' "${oom:-0}"

section 'Slow requests in the joppa journal (count, avg ms, max ms, tool or path)'
journal joppa | slow_summary || { warnings=$((warnings + 1)); echo 'WARNING: slow summary failed'; }

section 'Other joppa warnings and errors'
journal joppa | grep -v 'joppa: slow ' | problems 'joppa journal' 'error|warn|fail|timed? ?out|panic'

section 'Postgres warnings and errors'
journal 'postgresql*' | problems 'postgresql journal' 'WARNING|ERROR|FATAL|PANIC'
# The log file lines start with the UTC time, so the window compares that text.
if compgen -G '/var/log/postgresql/*.log' >/dev/null; then
    tail -q -n 5000 /var/log/postgresql/*.log | awk -v c="$cutoff" '$1 " " $2 >= c' |
        problems 'postgresql log file' 'WARNING|ERROR|FATAL|PANIC'
fi

section 'Caddy warnings and errors'
journal caddy | problems 'caddy journal' '"level":"(warn|error)"'

printf '\nTelemetry warnings: %d\n' "$warnings"
exit 0
