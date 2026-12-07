#!/usr/bin/env bash
set -euo pipefail

UPDATE_DIR="/var/lib/flashhub/update"
PENDING_FILE="${UPDATE_DIR}/pending.json"
APPLYING_FILE="${UPDATE_DIR}/applying.json"
RESULT_FILE="${UPDATE_DIR}/result.json"
LOCK_FILE="${UPDATE_DIR}/.apply.lock"
RELEASES_DIR="/opt/flashhub/releases"
CURRENT_LINK="/opt/flashhub/current"
BACKUP_DIR="/var/lib/flashhub/backups"
DATA_ROOT="/var/lib/flashhub"
SERVICE_NAME="flashhub.service"
HEALTH_URL="http://127.0.0.1:8080/api/health"

mkdir -p "$UPDATE_DIR" "$RELEASES_DIR" "$BACKUP_DIR"

exec 9>"$LOCK_FILE"
if ! flock -w 30 9; then
    echo "[flashhub-apply-update] ERROR: failed to acquire lock within 30s" >&2
    exit 1
fi

if [ ! -f "$PENDING_FILE" ]; then
    if [ -f "$APPLYING_FILE" ]; then
        echo "[flashhub-apply-update] WARN: removing stale applying.json without pending.json" >&2
        rm -f "$APPLYING_FILE"
    fi
    exit 0
fi

mv -f "$PENDING_FILE" "$APPLYING_FILE"

TMP_DIR=""
VERSION=""
TARBALL_REAL=""

now_ms() {
    local ms
    ms=$(date -u +%s%3N 2>/dev/null || true)
    if [[ "$ms" =~ ^[0-9]+$ ]]; then
        printf '%s' "$ms"
    else
        printf '%s' "$(( $(date -u +%s) * 1000 ))"
    fi
}

json_escape() {
    local s="$1"
    s=${s//\\/\\\\}
    s=${s//\"/\\\"}
    s=${s//$'\n'/ }
    s=${s//$'\r'/ }
    s=${s//$'\t'/ }
    printf '%s' "$s"
}

write_result() {
    local ok="$1"
    local ver="$2"
    local err_msg="${3:-}"
    local ts
    ts=$(now_ms)
    local tmp_res="${UPDATE_DIR}/.result.json.tmp"
    local esc_ver
    esc_ver=$(json_escape "$ver")

    if [ "$ok" = "true" ]; then
        printf '{"ok":true,"version":"%s","finished_at":%s,"error":null}\n' \
            "$esc_ver" "$ts" >"$tmp_res"
    else
        local esc_err
        esc_err=$(json_escape "$err_msg")
        printf '{"ok":false,"version":"%s","finished_at":%s,"error":"%s"}\n' \
            "$esc_ver" "$ts" "$esc_err" >"$tmp_res"
    fi
    chown flashhub:flashhub "$tmp_res" 2>/dev/null || true
    chmod 0644 "$tmp_res"
    mv -f "$tmp_res" "$RESULT_FILE"
}

cleanup() {
    if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup EXIT

fail_and_exit() {
    local msg="$1"
    echo "[flashhub-apply-update] ERROR: $msg" >&2
    write_result "false" "${VERSION:-unknown}" "$msg"
    rm -f "$APPLYING_FILE"
    exit 1
}

read_json_field() {
    local file="$1"
    local key="$2"
    if command -v jq >/dev/null 2>&1; then
        jq -r --arg k "$key" '.[$k] // empty' "$file"
    elif command -v python3 >/dev/null 2>&1; then
        python3 - "$file" "$key" <<'PY'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
val = data.get(sys.argv[2], "")
if val is not None:
    print(val)
PY
    else
        sed -n 's/^[[:space:]]*"'"$key"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$file" | head -n 1
    fi
}

VERSION=$(read_json_field "$APPLYING_FILE" "version" || true)
SHA256=$(read_json_field "$APPLYING_FILE" "sha256" || true)
TARBALL_RAW=$(read_json_field "$APPLYING_FILE" "tarball" || true)

if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$ ]]; then
    fail_and_exit "invalid version format"
fi

if [[ ! "$SHA256" =~ ^[0-9a-f]{64}$ ]]; then
    fail_and_exit "invalid sha256 format"
fi

if [ -z "$TARBALL_RAW" ]; then
    fail_and_exit "missing tarball path"
fi

TARBALL_REAL=$(realpath -m "$TARBALL_RAW" 2>/dev/null || true)
UPDATE_DIR_REAL=$(realpath -m "$UPDATE_DIR")
if [[ "$TARBALL_REAL" != "${UPDATE_DIR_REAL}/"* ]] || [ ! -f "$TARBALL_REAL" ]; then
    fail_and_exit "tarball path outside update directory or missing"
fi

ACTUAL_SHA=$(sha256sum "$TARBALL_REAL" | awk '{print $1}')
if [ "$ACTUAL_SHA" != "$SHA256" ]; then
    fail_and_exit "sha256 verification failed"
fi

TMP_DIR=$(mktemp -d /tmp/flashhub-update-XXXXXX)
if ! tar -xzf "$TARBALL_REAL" -C "$TMP_DIR"; then
    fail_and_exit "failed to extract tarball"
fi

SRC_DIR=""
if [ -f "${TMP_DIR}/flash-hub-server" ]; then
    SRC_DIR="$TMP_DIR"
else
    for d in "$TMP_DIR"/*; do
        if [ -d "$d" ] && [ -f "${d}/flash-hub-server" ]; then
            SRC_DIR="$d"
            break
        fi
    done
fi

if [ -z "$SRC_DIR" ]; then
    fail_and_exit "extracted package missing flash-hub-server"
fi

for required in "flash-hub-server" "flash-hub-cli" "flash-hub-relay" "web/index.html"; do
    if [ ! -f "${SRC_DIR}/${required}" ] || [ -L "${SRC_DIR}/${required}" ]; then
        fail_and_exit "extracted package missing required regular file: ${required}"
    fi
done

TARGET_DIR="${RELEASES_DIR}/${VERSION}"
STAGE_DIR="${RELEASES_DIR}/.${VERSION}.staging.$$"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR"
cp -a "${SRC_DIR}/." "$STAGE_DIR/"
chown -R root:root "$STAGE_DIR"
chmod -R u=rwX,go=rX "$STAGE_DIR"
chmod 0755 "${STAGE_DIR}/flash-hub-server" "${STAGE_DIR}/flash-hub-cli" "${STAGE_DIR}/flash-hub-relay"

rm -rf "$TARGET_DIR"
mv "$STAGE_DIR" "$TARGET_DIR"

PREV=""
if [ -L "$CURRENT_LINK" ] || [ -d "$CURRENT_LINK" ]; then
    PREV=$(readlink -f "$CURRENT_LINK" || true)
fi

systemctl stop "$SERVICE_NAME"

BACKUP_TS=$(date -u +%Y%m%dT%H%M%SZ)
BACKUP_FILE="${BACKUP_DIR}/flashhub-pre-${VERSION}-${BACKUP_TS}.tar.gz"
BACKUP_ITEMS=()
[ -d "${DATA_ROOT}/data" ] && BACKUP_ITEMS+=("data")
[ -d "${DATA_ROOT}/media" ] && BACKUP_ITEMS+=("media")
if [ ${#BACKUP_ITEMS[@]} -gt 0 ]; then
    if ! tar -czf "$BACKUP_FILE" -C "$DATA_ROOT" "${BACKUP_ITEMS[@]}"; then
        if [ -n "$PREV" ] && [ -d "$PREV" ]; then
            ln -sfn "$PREV" "$CURRENT_LINK"
        fi
        systemctl start "$SERVICE_NAME" || true
        fail_and_exit "cold backup failed"
    fi
    chmod 0600 "$BACKUP_FILE"
fi

ln -sfn "$TARGET_DIR" "$CURRENT_LINK"
if ! systemctl start "$SERVICE_NAME"; then
    if [ -n "$PREV" ] && [ -d "$PREV" ]; then
        ln -sfn "$PREV" "$CURRENT_LINK"
        systemctl restart "$SERVICE_NAME" || systemctl start "$SERVICE_NAME" || true
    fi
    fail_and_exit "failed to start flashhub.service after switching symlink"
fi

HEALTH_OK="false"
DEADLINE=$((SECONDS + 30))
while [ "$SECONDS" -lt "$DEADLINE" ]; do
    if curl -fsS --max-time 2 "$HEALTH_URL" >/dev/null 2>&1; then
        HEALTH_OK="true"
        break
    fi
    sleep 1
done

if [ "$HEALTH_OK" = "true" ]; then
    write_result "true" "$VERSION" ""
    rm -f "$TARBALL_REAL" "$APPLYING_FILE"
    exit 0
fi

# 健康检查超时：自动回滚旧软链并重启服务
if [ -n "$PREV" ] && [ -d "$PREV" ]; then
    ln -sfn "$PREV" "$CURRENT_LINK"
    systemctl restart "$SERVICE_NAME" || systemctl start "$SERVICE_NAME" || true
fi
fail_and_exit "health check timed out after 30s; rolled back to previous release"
