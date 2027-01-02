#!/usr/bin/env bash
# Runs as postgres. Systemd loads /etc/joppa/backup.env and optional backup-archive.env as root.
set -euo pipefail
umask 077

# Upload one local file to an S3-compatible endpoint (including GCS XML API) using curl SigV4.
# Uses a single PUT below MULTIPART_THRESHOLD (default 4 GiB) and S3 multipart upload above it.
upload_s3() {
    local endpoint=$1 bucket=$2 region=$3 access_key=$4 secret_key=$5 key=$6 file=$7
    local threshold=${MULTIPART_THRESHOLD:-4294967296}
    local part_bytes=${MULTIPART_PART_BYTES:-268435456}
    local url="${endpoint%/}/${bucket}/${key}"
    local size
    size=$(wc -c < "$file" | tr -d '[:space:]')
    if (( size <= threshold )); then
        curl --fail --silent --show-error --connect-timeout 10 --max-time 900 \
            --retry 3 --retry-delay 5 --aws-sigv4 "aws:amz:${region}:s3" \
            --user "${access_key}:${secret_key}" \
            --upload-file "$file" "$url" >/dev/null
        return
    fi

    local work
    work=$(mktemp -d "${backup_dir:-${TMPDIR:-/tmp}}/.mp.XXXXXX")
    local init_xml="$work/init.xml"
    local upload_id=""
    local encoded_id=""
    cleanup_mp() {
        if [[ -n "$encoded_id" ]]; then
            curl --silent --connect-timeout 10 --max-time 30 \
                --aws-sigv4 "aws:amz:${region}:s3" --user "${access_key}:${secret_key}" \
                -X DELETE "${url}?uploadId=${encoded_id}" >/dev/null 2>&1 || true
        fi
        rm -rf "$work"
    }

    if ! curl --fail --silent --show-error --connect-timeout 10 --max-time 60 \
        --retry 3 --retry-delay 5 --aws-sigv4 "aws:amz:${region}:s3" \
        --user "${access_key}:${secret_key}" \
        -X POST --data-binary "" "${url}?uploads" -o "$init_xml"; then
        cleanup_mp
        return 1
    fi
    upload_id=$(python3 -c '
import sys, xml.etree.ElementTree as ET
root = ET.parse(sys.argv[1]).getroot()
for el in root.iter():
    if el.tag.endswith("UploadId") and el.text:
        print(el.text.strip())
        sys.exit(0)
sys.exit(1)
' "$init_xml") || { cleanup_mp; return 1; }
    encoded_id=$(python3 -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "$upload_id")

    local manifest="$work/complete.xml"
    printf '<CompleteMultipartUpload>' > "$manifest"
    local offset=0 part_num=1
    while (( offset < size )); do
        local chunk="$work/part.bin"
        local hdrs="$work/part.hdr"
        python3 -c '
import sys
src, dst, off, n = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
with open(src, "rb") as fin, open(dst, "wb") as fout:
    fin.seek(off)
    rem = n
    while rem > 0:
        buf = fin.read(min(rem, 4 * 1024 * 1024))
        if not buf:
            break
        fout.write(buf)
        rem -= len(buf)
' "$file" "$chunk" "$offset" "$part_bytes"
        if ! curl --fail --silent --show-error --connect-timeout 10 --max-time 600 \
            --retry 3 --retry-delay 5 --aws-sigv4 "aws:amz:${region}:s3" \
            --user "${access_key}:${secret_key}" \
            -H "Expect:" --dump-header "$hdrs" --upload-file "$chunk" \
            "${url}?partNumber=${part_num}&uploadId=${encoded_id}" >/dev/null; then
            cleanup_mp
            return 1
        fi
        local etag
        etag=$(awk 'tolower($1)=="etag:" {sub(/\r$/,"",$2); val=$2} END {print val}' "$hdrs")
        if [[ -z "$etag" ]]; then
            echo "Missing ETag on multipart part ${part_num}" >&2
            cleanup_mp
            return 1
        fi
        printf '<Part><PartNumber>%d</PartNumber><ETag>%s</ETag></Part>' "$part_num" "$etag" >> "$manifest"
        rm -f "$chunk" "$hdrs"
        offset=$(( offset + part_bytes ))
        part_num=$(( part_num + 1 ))
    done
    printf '</CompleteMultipartUpload>' >> "$manifest"

    local done_xml="$work/complete_resp.xml"
    if ! curl --fail --silent --show-error --connect-timeout 10 --max-time 120 \
        --retry 3 --retry-delay 5 --aws-sigv4 "aws:amz:${region}:s3" \
        --user "${access_key}:${secret_key}" \
        -X POST -H "Content-Type: application/xml" --data-binary "@$manifest" \
        "${url}?uploadId=${encoded_id}" -o "$done_xml"; then
        cleanup_mp
        return 1
    fi
    if ! python3 -c '
import sys, xml.etree.ElementTree as ET
root = ET.parse(sys.argv[1]).getroot()
if root.tag.endswith("Error"):
    sys.exit(1)
' "$done_xml"; then
        echo "Multipart upload completion returned an error XML" >&2
        cleanup_mp
        return 1
    fi
    encoded_id=""
    rm -rf "$work"
}

if [[ "${BACKUP_LIB_ONLY:-0}" == "1" ]]; then
    return 0
fi

: "${SPACES_BUCKET:?}" "${SPACES_ENDPOINT:?}" "${SPACES_REGION:?}"
: "${AWS_ACCESS_KEY_ID:?}" "${AWS_SECRET_ACCESS_KEY:?}"
[[ "$SPACES_ENDPOINT" == https://* ]] || { echo 'Spaces endpoint must use HTTPS' >&2; exit 1; }
if [[ -n "${ARCHIVE_BUCKET:-}" ]]; then
    : "${ARCHIVE_ENDPOINT:?}" "${ARCHIVE_ACCESS_KEY_ID:?}" "${ARCHIVE_SECRET_ACCESS_KEY:?}"
    [[ "$ARCHIVE_ENDPOINT" == https://* ]] || { echo 'Archive endpoint must use HTTPS' >&2; exit 1; }
fi
backup_dir=/var/backups/joppa
install -d -m 700 "$backup_dir"
exec 9>"$backup_dir/.backup.lock"
flock -n 9 || exit 0
stamp=$(date -u +%Y%m%dT%H%M%SZ)
temporary=$(mktemp "$backup_dir/.joppa-$stamp.XXXXXX")
trap 'rm -f "$temporary"' EXIT
pg_dump --format=custom --no-owner --no-acl \
    --exclude-table-data=joppa.search_revisions \
    --exclude-table-data=joppa.search_documents \
    --exclude-table-data=joppa.search_state \
    --exclude-table-data=joppa.search_pending \
    --file="$temporary" joppa
pg_restore --list "$temporary" >/dev/null
put() {
    upload_s3 "$SPACES_ENDPOINT" "$SPACES_BUCKET" "$SPACES_REGION" \
        "$AWS_ACCESS_KEY_ID" "$AWS_SECRET_ACCESS_KEY" "$1" "$temporary"
}
put "postgres/joppa-$stamp.dump"
put "postgres/latest.dump"
printf 'Backup uploaded: joppa-%s.dump\n' "$stamp"
if [[ -n "${ARCHIVE_BUCKET:-}" ]]; then
    archive_prefix="${ARCHIVE_PREFIX:-postgres}"
    archive_prefix="${archive_prefix#/}"
    archive_prefix="${archive_prefix%/}"
    archive_key="${archive_prefix:+$archive_prefix/}joppa-$stamp.dump"
    upload_s3 "$ARCHIVE_ENDPOINT" "$ARCHIVE_BUCKET" "${ARCHIVE_REGION:-auto}" \
        "$ARCHIVE_ACCESS_KEY_ID" "$ARCHIVE_SECRET_ACCESS_KEY" "$archive_key" "$temporary"
    printf 'Archive backup uploaded: %s\n' "$archive_key"
fi
# The EXIT trap removes the temporary dump on success or failure. Remote buckets hold the archive.
