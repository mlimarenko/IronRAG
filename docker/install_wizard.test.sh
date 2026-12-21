#!/usr/bin/env bash
# Unit + offline-integration tests for install.sh (the setup wizard).
#
# Two layers:
#   1. Pure functions sourced from install.sh (IRONRAG_INSTALL_SOURCE_ONLY=1):
#      sizing calibration, CPU clamp, atomic/secret-safe .env merge.
#   2. The full main flow run offline (IRONRAG_INSTALL_SKIP_DOWNLOAD=1 +
#      IRONRAG_INSTALL_SKIP_DEPLOY=1): proves provider secrets survive a re-run
#      and that resource caps follow the documented update semantics.
#
# Run: docker/install_wizard.test.sh   (no Docker or network required)
set -uo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL_SH="${ROOT_DIR}/install.sh"

PASS=0
FAIL=0
fail() { FAIL=$((FAIL + 1)); printf 'FAIL: %s\n' "$*" >&2; }
pass() { PASS=$((PASS + 1)); }
check() { # check <name> <actual> <expected>
  if [ "$2" = "$3" ]; then pass; else fail "$1: expected [$3], got [$2]"; fi
}
encode_provider_map() {
  printf '%s' "$1" | base64 | tr -d '\n'
}

# ── Layer 1: source the pure functions. ─────────────────────────────────────
# shellcheck disable=SC1090
IRONRAG_INSTALL_SOURCE_ONLY=1 source "$INSTALL_SH"
set +eu  # install.sh enables `set -euo pipefail`; relax it for assertions.
setup_colors  # define C_* (no colour when piped)
echo "── normalized installer has no migration checksum repair path ──"
for obsolete in checksum-drift _sqlx_migrations sha384sum 'UPDATE _sqlx_migrations' '/app/migrations/'; do
  if grep -Fq -- "$obsolete" "$INSTALL_SH"; then
    fail "installer still contains obsolete migration repair token: $obsolete"
  else
    pass
  fi
done

echo "── distribution contract: every documented root env key is consumed by Compose ──"
missing_compose_keys=""
while IFS= read -r key; do
  case "$key" in
    *)
      if ! grep -Eq -- "(^|[^A-Z0-9_])${key}([^A-Z0-9_]|$)" "${ROOT_DIR}/docker-compose.yml"; then
        missing_compose_keys="${missing_compose_keys}${missing_compose_keys:+ }${key}"
      fi
      ;;
  esac
done < <(
  sed -nE 's/^[[:space:]]*#?[[:space:]]*([A-Z][A-Z0-9_]*)=.*/\1/p' \
    "${ROOT_DIR}/.env.example" | sort -u
)
check "root .env.example has no ignored Compose keys" "$missing_compose_keys" ""

echo "── profiles size native parsing and remote Vision ──"
check "4 GiB -> micro" "$(recommend_profile 4096)" "micro"
check "below 8 GiB -> micro" "$(recommend_profile 8191)" "micro"
check "8 GiB -> small" "$(recommend_profile 8192)" "small"
check "below 16 GiB -> small" "$(recommend_profile 16383)" "small"
check "16 GiB -> medium" "$(recommend_profile 16384)" "medium"
check "20 GiB -> medium" "$(recommend_profile 20480)" "medium"
check "30 GiB -> medium" "$(recommend_profile 30720)" "medium"
check "32 GiB -> large" "$(recommend_profile 32768)" "large"
check "64 GiB -> large" "$(recommend_profile 65536)" "large"

compute_plan 4 4096 "micro"
check "micro profile" "$REC_PROFILE" "micro"
check "micro db mem" "$REC_DB_MEM" "1024"
check "micro backend" "$REC_BACKEND_MEM" "768"
check "micro worker" "$REC_WORKER_MEM" "1280"
check "micro cache" "$REC_CACHE_MEM" "160"
check "micro frontend" "$REC_FRONTEND_MEM" "128"
check "micro steady" "$REC_STEADY_MIB" "3360"
check "micro fits 4G" "$REC_FITS" "1"
check "micro provider max" "$REC_PROVIDER_MAX_OUTBOUND" "8"
check "micro provider reserve" "$REC_PROVIDER_QUERY_RESERVED" "2"

compute_plan 8 20480 ""
check "medium profile" "$REC_PROFILE" "medium"
check "medium db mem" "$REC_DB_MEM" "4096"
check "medium backend" "$REC_BACKEND_MEM" "768"
check "medium worker" "$REC_WORKER_MEM" "1536"
check "medium steady" "$REC_STEADY_MIB" "6688"
check "medium startup" "$REC_STARTUP_MIB" "8352"
check "medium cache" "$REC_CACHE_MEM" "160"
check "Redis cache ceiling leaves allocator headroom" "$([ "$REC_REDIS_MAXMEMORY" -lt "$REC_CACHE_MEM" ] && echo yes)" "yes"
check "medium frontend" "$REC_FRONTEND_MEM" "128"
check "medium db cpus" "$REC_DB_CPUS" "3.00"
check "medium be cpus" "$REC_BACKEND_CPUS" "2.00"
check "medium fe cpus" "$REC_FRONTEND_CPUS" "0.50"
check "medium fits 20G" "$REC_FITS" "1"
check "medium provider max" "$REC_PROVIDER_MAX_OUTBOUND" "16"
check "medium provider reserve" "$REC_PROVIDER_QUERY_RESERVED" "4"
compute_plan 8 16384 ""
check "medium fits 16 GiB host" "$REC_FITS" "1"
compute_plan 8 8192 "medium"
check "forced medium fits steady but not cold startup on 8 GiB" "$REC_FITS" "0"

compute_plan 16 32768 ""
check "large profile" "$REC_PROFILE" "large"
check "large db mem" "$REC_DB_MEM" "8192"
check "large worker" "$REC_WORKER_MEM" "1536"
check "large steady" "$REC_STEADY_MIB" "10784"
check "large fits 32G" "$REC_FITS" "1"
compute_plan 4 8192 "small"
check "small profile" "$REC_PROFILE" "small"
check "small steady" "$REC_STEADY_MIB" "4640"
check "small fits 8G" "$REC_FITS" "1"
compute_plan 2 2048 "micro"
check "2 GiB micro forced -> no fit" "$REC_FITS" "0"

echo "── clamp_cpu: clamps to cores, floors at 0.25 ──"
check "600cc / 2 cores"  "$(clamp_cpu 600 2)"  "2.00"
check "600cc / 32 cores" "$(clamp_cpu 600 32)" "6.00"
check "50cc / 32 cores"  "$(clamp_cpu 50 32)"  "0.50"
check "10cc / 1 core"    "$(clamp_cpu 10 1)"   "0.25"

echo "── mib_to_gib_str ──"
check "4096 -> 4.0"   "$(mib_to_gib_str 4096)"  "4.0"
check "16384 -> 16.0" "$(mib_to_gib_str 16384)" "16.0"

echo "── latest tag parsing ──"
TMP_TAGS_JSON="$(mktemp)"
cat >"$TMP_TAGS_JSON" <<'JSON'
[
  {"name": "v0.5.9"},
  {"name": "v0.5.10"},
  {"name": "v0.6.0-rc.1"},
  {"name": "example"}
]
JSON
check "latest stable semver tag wins" "$(extract_latest_semver_tag_from_file "$TMP_TAGS_JSON")" "v0.5.10"
cat >"$TMP_TAGS_JSON" <<'JSON'
[
  {"name": "example"},
  {"name": "v0.6.0-rc.1"}
]
JSON
check "no stable semver tag returns empty" "$(extract_latest_semver_tag_from_file "$TMP_TAGS_JSON")" ""
rm -f "$TMP_TAGS_JSON"

echo "── env_file_set: atomic, verbatim, no clobber (the operator's #1 fear) ──"
TMP_ENV="$(mktemp)"
# A key whose value contains every sed-hostile character: & \ | $ /
SECRET_VAL='sk-Aa&Bb\Cc|Dd$Ee/Ff'  # pragma: allowlist secret  (synthetic test value)
{
  printf 'IRONRAG_TEST_SECRET=%s\n' "$SECRET_VAL"
  printf 'IRONRAG_PORT=19000\n'
  printf '# a comment line\n'
  printf 'IRONRAG_POSTGRES_PASSWORD=pgsecret123\n'  # pragma: allowlist secret
} >"$TMP_ENV"

env_file_set IRONRAG_PORT 8080 "$TMP_ENV"
env_file_set IRONRAG_DB_MEMORY_LIMIT 4096M "$TMP_ENV"
check "preserves special-char key" "$(env_get IRONRAG_TEST_SECRET "$TMP_ENV")" "$SECRET_VAL"
check "preserves pg password"      "$(env_get IRONRAG_POSTGRES_PASSWORD "$TMP_ENV")" "pgsecret123"
check "updates existing in place"  "$(env_get IRONRAG_PORT "$TMP_ENV")" "8080"
check "appends new key"            "$(env_get IRONRAG_DB_MEMORY_LIMIT "$TMP_ENV")" "4096M"
check "comment preserved"          "$(grep -c '^# a comment line$' "$TMP_ENV")" "1"
# Idempotent update: re-set the same key, exactly one occurrence remains.
env_file_set IRONRAG_PORT 8080 "$TMP_ENV"
check "no duplicate on re-set"     "$(grep -c '^IRONRAG_PORT=' "$TMP_ENV")" "1"
# Value with & and | written verbatim and read back unchanged.
env_file_set IRONRAG_TEST_SECRET 'new&val|with\specials' "$TMP_ENV"
check "verbatim special write"     "$(env_get IRONRAG_TEST_SECRET "$TMP_ENV")" 'new&val|with\specials'
rm -f "$TMP_ENV"

echo "── provider key JSON map: exact kinds, stable order, fail-closed validation ──"
PROVIDER_JSON_A='{"zeta-gateway":"  value$#\"\\юникод  ","alpha.7":"alpha-secret","zeta_gateway":"underscore-secret"}' # pragma: allowlist secret
PROVIDER_JSON_B='{"zeta_gateway":"underscore-secret","zeta-gateway":"  value$#\"\\юникод  ","alpha.7":"alpha-secret"}' # pragma: allowlist secret
NORMALIZED_A="$(normalize_provider_api_keys_b64 "$(encode_provider_map "$PROVIDER_JSON_A")")"
NORMALIZED_B="$(normalize_provider_api_keys_b64 "$(encode_provider_map "$PROVIDER_JSON_B")")"
check "provider JSON accepts arbitrary exact kinds" "$?" "0"
check "provider JSON normalized ordering is stable" \
  "$( [ "$NORMALIZED_A" = "$NORMALIZED_B" ] && echo yes || echo no )" "yes"
check "hyphen/dot/underscore kinds stay distinct" \
  "$(printf '%s' "$NORMALIZED_A" | base64 -d | python3 -c 'import json,sys; value=json.load(sys.stdin); print("yes" if len(value)==3 and set(value)=={"zeta-gateway","alpha.7","zeta_gateway"} else "no")')" "yes"
check "credential leading/trailing whitespace stays byte-exact" \
  "$(printf '%s' "$NORMALIZED_A" | base64 -d | python3 -c 'import json,sys; value=json.load(sys.stdin); print("yes" if value["zeta-gateway"] == "  value$#\"\\юникод  " else "no")')" "yes"
normalize_provider_api_keys_b64 " $(encode_provider_map "$PROVIDER_JSON_A")" >/dev/null 2>&1
check "surrounding base64 whitespace rejected" "$?" "2"
normalize_provider_api_keys_b64 \
  "$(encode_provider_map '{"duplicate":"first-secret","duplicate":"second-secret"}')" >/dev/null 2>&1 # pragma: allowlist secret
check "duplicate provider kind rejected" "$?" "2"
normalize_provider_api_keys_b64 \
  "$(encode_provider_map '{"invalid kind":"secret-value"}')" >/dev/null 2>&1 # pragma: allowlist secret
check "whitespace provider kind rejected" "$?" "2"
TOO_MANY_PROVIDER_ENTRIES="$(python3 -c 'import json; print(json.dumps({f"provider-{index}": "value" for index in range(257)}, separators=(",", ":")))')"
normalize_provider_api_keys_b64 "$(encode_provider_map "$TOO_MANY_PROVIDER_ENTRIES")" >/dev/null 2>&1
check "provider entry count is bounded" "$?" "2"
validate_provider_key_name IRONRAG_ANYTHING_API_KEY 2>/dev/null
check "removed convention detected structurally" "$?" 2

echo "── release image pin sync: official pins update, custom overrides survive ──"
TMP_ENV="$(mktemp)"
{
  printf 'IRONRAG_BACKEND_IMAGE=pipingspace/ironrag-backend:v0.5.1\n'
  printf 'IRONRAG_FRONTEND_IMAGE=docker.io/pipingspace/ironrag-frontend:v0.5.1\n'
} >"$TMP_ENV"
IRONRAG_IMAGE_PINS_UPDATED=0
IRONRAG_TARGET_IMAGE_TAG=""
sync_release_image_pins "$TMP_ENV" "v0.5.2"
check "official backend pin updated"  "$(env_get IRONRAG_BACKEND_IMAGE "$TMP_ENV")" "pipingspace/ironrag-backend:v0.5.2"
check "official frontend pin updated" "$(env_get IRONRAG_FRONTEND_IMAGE "$TMP_ENV")" "pipingspace/ironrag-frontend:v0.5.2"
check "pin update flag set"           "$IRONRAG_IMAGE_PINS_UPDATED" "1"
rm -f "$TMP_ENV"

TMP_ENV="$(mktemp)"
{
  printf 'IRONRAG_BACKEND_IMAGE=ironrag-backend:local\n'
  printf 'IRONRAG_FRONTEND_IMAGE=registry.example.invalid/ironrag-frontend:v0.5.1\n'
  printf 'IRONRAG_REDIS_IMAGE=redis:8.10.1\n'
} >"$TMP_ENV"
IRONRAG_IMAGE_PINS_UPDATED=0
sync_release_image_pins "$TMP_ENV" "v0.5.2"
check "custom backend override kept"  "$(env_get IRONRAG_BACKEND_IMAGE "$TMP_ENV")" "ironrag-backend:local"
check "custom frontend override kept" "$(env_get IRONRAG_FRONTEND_IMAGE "$TMP_ENV")" "registry.example.invalid/ironrag-frontend:v0.5.1"
check "unrelated image kept"          "$(env_get IRONRAG_REDIS_IMAGE "$TMP_ENV")" "redis:8.10.1"
check "pin update flag clear"         "$IRONRAG_IMAGE_PINS_UPDATED" "0"
rm -f "$TMP_ENV"

# ── Layer 2: offline integration of the full main flow. ─────────────────────
echo "── integration: non-interactive re-run preserves provider secrets ──"
run_install() { # run_install <dir> [extra args...]
  local dir="$1"; shift
  IRONRAG_NONINTERACTIVE=1 \
  IRONRAG_INSTALL_SKIP_DOWNLOAD=1 \
  IRONRAG_INSTALL_SKIP_DEPLOY=1 \
  IRONRAG_DETECT_CPUS=8 \
  IRONRAG_DETECT_MEM_MIB=20480 \
    bash "$INSTALL_SH" local "$dir" "$@" </dev/null >/dev/null 2>&1
}

run_install_version() { # run_install_version <version> <dir> [extra args...]
  local version="$1" dir="$2"; shift 2
  IRONRAG_NONINTERACTIVE=1 \
  IRONRAG_INSTALL_SKIP_DOWNLOAD=1 \
  IRONRAG_INSTALL_SKIP_DEPLOY=1 \
  IRONRAG_DETECT_CPUS=8 \
  IRONRAG_DETECT_MEM_MIB=20480 \
    bash "$INSTALL_SH" "$version" "$dir" "$@" </dev/null >/dev/null 2>&1
}

echo "── integration: 8 GiB host automatically selects small ──"
LOW_MEMORY_WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${LOW_MEMORY_WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example" "${LOW_MEMORY_WORK}/.env.example"
IRONRAG_NONINTERACTIVE=1 IRONRAG_INSTALL_SKIP_DOWNLOAD=1 IRONRAG_INSTALL_SKIP_DEPLOY=1 \
  IRONRAG_DETECT_CPUS=4 IRONRAG_DETECT_MEM_MIB=8192 \
  bash "$INSTALL_SH" local "$LOW_MEMORY_WORK" </dev/null >/dev/null 2>&1
check "8 GiB default install succeeds" "$?" "0"
check "8 GiB worker sized small" "$(env_get IRONRAG_WORKER_MEMORY_LIMIT "${LOW_MEMORY_WORK}/.env")" "1536M"
check "fresh install has no local OCR toggle" "$(env_get IRONRAG_XBERG_OCR_ENABLED "${LOW_MEMORY_WORK}/.env")" ""
# Existing obsolete settings are retained as operator data, not regenerated.
env_file_set IRONRAG_XBERG_OCR_ENABLED false "${LOW_MEMORY_WORK}/.env"
IRONRAG_NONINTERACTIVE=1 IRONRAG_INSTALL_SKIP_DOWNLOAD=1 IRONRAG_INSTALL_SKIP_DEPLOY=1 \
  IRONRAG_DETECT_CPUS=4 IRONRAG_DETECT_MEM_MIB=8192 \
  bash "$INSTALL_SH" --profile micro local "$LOW_MEMORY_WORK" </dev/null >/dev/null 2>&1
check "8 GiB re-run succeeds" "$?" "0"
check "obsolete setting preserved on re-run" "$(env_get IRONRAG_XBERG_OCR_ENABLED "${LOW_MEMORY_WORK}/.env")" "false"
check "profile change preserves pinned worker cap" "$(env_get IRONRAG_WORKER_MEMORY_LIMIT "${LOW_MEMORY_WORK}/.env")" "1536M"
rm -rf "$LOW_MEMORY_WORK"

# The API's admin-bootstrap contract (validate_ui_bootstrap_admin_settings):
# login, email and password are all set or all unset. Report the .env state as
# three digits so a partial trio is visible rather than merely "not 111".
admin_trio_state() { # admin_trio_state <env-file> -> e.g. 110
  local key state=""
  for key in \
    IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN \
    IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL \
    IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD
  do
    if [ -n "$(env_get "$key" "$1")" ]; then state="${state}1"; else state="${state}0"; fi
  done
  printf '%s' "$state"
}

# Synthetic admin-bootstrap values, distinct per case so every assertion proves
# the value it supplied was the one written. Never real credentials.
ENV_ADMIN_EMAIL='ops.admin+env@example.com'     # synthetic
ENV_ADMIN_PW='pw&with|specials'                 # pragma: allowlist secret (synthetic)
PTY_ADMIN_EMAIL='interactive.admin@example.com' # synthetic
PTY_ADMIN_PW='pty-admin-pw-0007'                # pragma: allowlist secret (synthetic)

echo "── integration: removed provider-specific env convention fails fast ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
printf 'IRONRAG_ARBITRARY_API_KEY=legacy-secret\n' >"${WORK}/.env" # pragma: allowlist secret
run_install "$WORK"
check "removed provider env exits 2" "$?" "2"
check "removed provider env remains byte-identical" \
  "$(env_get IRONRAG_ARBITRARY_API_KEY "${WORK}/.env")" "legacy-secret"
rm -rf "$WORK"

WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
LIVE_PROVIDER_MAP_B64="$(encode_provider_map '{"alpha7":"sk-live-secret-0001","zeta-gateway":"ds-live&secret|0002"}')" # pragma: allowlist secret
# Seed an .env that already holds live secrets and NO pinned caps.
{
  printf 'IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64=%s\n' "$LIVE_PROVIDER_MAP_B64"
  printf 'IRONRAG_POSTGRES_PASSWORD=pg-live-pw-0003\n'     # pragma: allowlist secret
  printf 'IRONRAG_BOOTSTRAP_TOKEN=boot-0004\n'             # pragma: allowlist secret
  printf 'IRONRAG_CREDENTIAL_MASTER_KEY=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n' # pragma: allowlist secret
} >"${WORK}/.env"

run_install "$WORK"
rc=$?
check "exit 0 on re-run" "$rc" "0"
check "provider JSON intact" \
  "$(env_get IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64 "${WORK}/.env")" \
  "$LIVE_PROVIDER_MAP_B64"
check "pg password intact"  "$(env_get IRONRAG_POSTGRES_PASSWORD "${WORK}/.env")" "pg-live-pw-0003"
check "boot token intact"   "$(env_get IRONRAG_BOOTSTRAP_TOKEN "${WORK}/.env")"  "boot-0004"
check "credential key intact" "$(env_get IRONRAG_CREDENTIAL_MASTER_KEY "${WORK}/.env")" "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
# Caps were absent -> filled in.
check "caps filled on update" "$([ -n "$(env_get IRONRAG_DB_MEMORY_LIMIT "${WORK}/.env")" ] && echo yes)" "yes"
check "provider cap filled on update" "$(env_get IRONRAG_PROVIDER_CONCURRENCY_MAX_OUTBOUND "${WORK}/.env")" "16"
check "provider reserve filled on update" "$(env_get IRONRAG_PROVIDER_CONCURRENCY_QUERY_RESERVED "${WORK}/.env")" "4"
# No leftover backup file.
check "no .env.bak left" "$([ -e "${WORK}/.env.bak" ] && echo present || echo gone)" "gone"
check "no staged .env left" "$(find "$WORK" -maxdepth 1 -name '.env.next.*' -print -quit)" ""
rm -rf "$WORK"

echo "── integration: TERM during staged .env write keeps live secrets atomic ──"
WORK="$(mktemp -d)"
ORIGINAL_ENV="$(mktemp)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
SIGNAL_PROVIDER_MAP_B64="$(encode_provider_map '{"alpha7":"sk-signal-secret-0001"}')" # pragma: allowlist secret
{
  printf 'IRONRAG_PORT=19000\n'
  printf 'IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64=%s\n' "$SIGNAL_PROVIDER_MAP_B64"
  printf 'IRONRAG_CREDENTIAL_MASTER_KEY=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n' # pragma: allowlist secret
} >"${WORK}/.env"
cp "${WORK}/.env" "$ORIGINAL_ENV"
IRONRAG_NONINTERACTIVE=1 \
IRONRAG_INSTALL_SKIP_DOWNLOAD=1 \
IRONRAG_INSTALL_SKIP_DEPLOY=1 \
  bash -c '
    IRONRAG_INSTALL_SOURCE_ONLY=1 source "$0"
    sync_release_image_pins() { kill -TERM "$$"; }
    run_main "$@"
  ' "$INSTALL_SH" local "$WORK" --port 19111 </dev/null >/dev/null 2>&1
signal_rc=$?
check "TERM after writing staged port exits 143" "$signal_rc" "143"
check "TERM leaves live .env byte-identical" "$(cmp -s "$ORIGINAL_ENV" "${WORK}/.env" && echo yes || echo no)" "yes"
check "TERM removes secret-bearing stage" "$(find "$WORK" -maxdepth 1 -name '.env.next.*' -print -quit)" ""
rm -f "$ORIGINAL_ENV"
rm -rf "$WORK"

echo "── integration: release re-run upgrades official image tags ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
RELEASE_PROVIDER_MAP_B64="$(encode_provider_map '{"alpha7":"sk-release-pin-0001"}')" # pragma: allowlist secret
{
  printf 'IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64=%s\n' "$RELEASE_PROVIDER_MAP_B64"
  printf 'IRONRAG_BACKEND_IMAGE=pipingspace/ironrag-backend:v0.5.1\n'
  printf 'IRONRAG_FRONTEND_IMAGE=pipingspace/ironrag-frontend:v0.5.1\n'
} >"${WORK}/.env"
run_install_version "v0.5.2" "$WORK"
check "release backend image tag upgraded"  "$(env_get IRONRAG_BACKEND_IMAGE "${WORK}/.env")" "pipingspace/ironrag-backend:v0.5.2"
check "release frontend image tag upgraded" "$(env_get IRONRAG_FRONTEND_IMAGE "${WORK}/.env")" "pipingspace/ironrag-frontend:v0.5.2"
check "release secret intact" \
  "$(env_get IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64 "${WORK}/.env")" \
  "$RELEASE_PROVIDER_MAP_B64"
rm -rf "$WORK"

echo "── integration: fresh release install pins image tags deterministically ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
run_install_version "v0.5.2" "$WORK"
check "fresh backend image tag pinned"  "$(env_get IRONRAG_BACKEND_IMAGE "${WORK}/.env")" "pipingspace/ironrag-backend:v0.5.2"
check "fresh frontend image tag pinned" "$(env_get IRONRAG_FRONTEND_IMAGE "${WORK}/.env")" "pipingspace/ironrag-frontend:v0.5.2"
rm -rf "$WORK"

echo "── integration: re-run keeps pinned caps unless --recompute-resources ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
PINNED_PROVIDER_MAP_B64="$(encode_provider_map '{"alpha7":"sk-pinned-0001"}')" # pragma: allowlist secret
{
  printf 'IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64=%s\n' "$PINNED_PROVIDER_MAP_B64"
  printf 'IRONRAG_DB_MEMORY_LIMIT=9999M\n'
} >"${WORK}/.env"

run_install "$WORK"
check "pinned cap preserved" "$(env_get IRONRAG_DB_MEMORY_LIMIT "${WORK}/.env")" "9999M"
{
  printf 'IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64=%s\n' "$PINNED_PROVIDER_MAP_B64"
  printf 'export IRONRAG_WORKER_MEMORY_LIMIT = 2304M\n'
} >"${WORK}/.env"
run_install "$WORK"
check "exported worker-only cap preserved" "$(env_get IRONRAG_WORKER_MEMORY_LIMIT "${WORK}/.env")" "2304M"
plan="$(IRONRAG_DETECT_CPUS=4 IRONRAG_DETECT_MEM_MIB=6144 bash "$INSTALL_SH" \
  --plan-only local "$WORK" </dev/null 2>&1)"
check "rerun without a profile warns that actual fit is unknown" \
  "$(grep -Fq 'Upgrade memory fit is unknown' <<< "$plan" && echo yes)" "yes"
plan="$(IRONRAG_DETECT_CPUS=4 IRONRAG_DETECT_MEM_MIB=6144 bash "$INSTALL_SH" \
  --profile small --plan-only local "$WORK" </dev/null 2>&1)"
check "running-upgrade overlap warned on 6 GiB" \
  "$(grep -Fq 'Upgrade overlap (6688 MiB) exceeds' <<< "$plan" && echo yes)" "yes"
run_install "$WORK" --profile micro --recompute-resources
check "explicit recompute replaces the worker-only cap" \
  "$(env_get IRONRAG_WORKER_MEMORY_LIMIT "${WORK}/.env")" "1280M"
check "recompute removed the previous exported assignment" \
  "$(! grep -q '^export IRONRAG_WORKER_MEMORY_LIMIT' "${WORK}/.env" && echo yes)" "yes"
check "recompute writes profile provider cap" "$(env_get IRONRAG_PROVIDER_CONCURRENCY_MAX_OUTBOUND "${WORK}/.env")" "8"
check "recompute writes profile provider reserve" "$(env_get IRONRAG_PROVIDER_CONCURRENCY_QUERY_RESERVED "${WORK}/.env")" "2"
check "key still intact after recompute" \
  "$(env_get IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64 "${WORK}/.env")" \
  "$PINNED_PROVIDER_MAP_B64"

multiline_fixture="$(cat <<'EOF'
'fixture start
export IRONRAG_WORKER_MEMORY_LIMIT = 2304M
fixture end'
EOF
)"
{
  printf 'IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN=fixture-admin\n'
  printf 'IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL=admin@example.test\n'
  printf 'IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD=%s\n' "$multiline_fixture"
} >"${WORK}/.env"
run_install "$WORK" --profile micro
check "a line in a quoted value is not a resource pin" \
  "$(env_get IRONRAG_WORKER_MEMORY_LIMIT "${WORK}/.env")" "1280M"
run_install "$WORK" --profile small --recompute-resources
check "recompute preserves the complete multiline value" \
  "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD "${WORK}/.env")" "$multiline_fixture"
check "recompute updates the top-level worker cap" \
  "$(env_get IRONRAG_WORKER_MEMORY_LIMIT "${WORK}/.env")" "1536M"
printf "COMPOSE_PROJECT_NAME='fixture' IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD=%s\n" \
  "$multiline_fixture" >"${WORK}/.env"
cp "${WORK}/.env" "${WORK}/.expected"
env_file_set IRONRAG_WORKER_MEMORY_LIMIT 1280M "${WORK}/.env" 2>/dev/null
check "rewrite refuses multiple assignments on a quoted dotenv line" "$?" "2"
check "refused rewrite leaves the file untouched" \
  "$(cmp -s "${WORK}/.expected" "${WORK}/.env" && echo yes)" "yes"
rm -rf "$WORK"

echo "── integration: fresh .env without openssl ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
(
  command() {
    if [[ "$1" == -v && "$2" == openssl ]]; then return 1; fi
    builtin command "$@"
  }
  export -f command
  run_install "$WORK"
) || fail "offline install without openssl"
check "fresh .env created" "$([ -f "${WORK}/.env" ] && echo yes)" "yes"
for name in IRONRAG_POSTGRES_PASSWORD IRONRAG_BOOTSTRAP_TOKEN; do
  if [[ "$(env_get "$name" "${WORK}/.env")" =~ ^[0-9a-f]{48}$ ]]; then pass; else fail "$name must contain 48 hex digits"; fi
done
credential_key="$(env_get IRONRAG_CREDENTIAL_MASTER_KEY "${WORK}/.env")"
check "minted credential key" "$([ "${#credential_key}" -eq 44 ] && echo yes)" "yes"
check "caps written fresh"  "$([ -n "$(env_get IRONRAG_DB_MEMORY_LIMIT "${WORK}/.env")" ] && echo yes)" "yes"
rm -rf "$WORK"

echo "── integration: interactive prompts via pseudo-tty (keep vs change) ──"
# The wizard reads prompts from /dev/tty, so this is the only layer that
# exercises ask()/ask_secret() for real and guards the dynamic-scope shadowing
# bug (a caller var colliding with a helper local) that only bites interactively.
# Best-effort: skip cleanly where util-linux `script` (a pty) is unavailable.
if command -v script >/dev/null 2>&1; then
  IWORK="$(mktemp -d)"
  cp "${ROOT_DIR}/docker-compose.yml" "${IWORK}/"
  cp "${ROOT_DIR}/.env.example"      "${IWORK}/"
  INTERACTIVE_PROVIDER_MAP_B64="$(encode_provider_map '{"alpha7":"sk-keep-EXISTING"}')" # pragma: allowlist secret
  printf 'IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64=%s\n' "$INTERACTIVE_PROVIDER_MAP_B64" >"${IWORK}/.env"
  # Four prompts: profile, port, admin login, review confirmation. Provider
  # credentials are managed by the generic env namespace or the UI, so the
  # wizard never needs a hardcoded provider prompt catalog.
  printf '\n\n\n\n' >"${IWORK}/answers.txt"
  if script -qec \
       "IRONRAG_INSTALL_SKIP_DEPLOY=1 IRONRAG_INSTALL_SKIP_DOWNLOAD=1 bash ${INSTALL_SH} --interactive local ${IWORK}" \
       /dev/null <"${IWORK}/answers.txt" >"${IWORK}/session.log" 2>&1; then
    check "interactive: generic provider key kept" \
      "$(env_get IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64 "${IWORK}/.env")" \
      "$INTERACTIVE_PROVIDER_MAP_B64"
    check "interactive: caps written"            "$([ -n "$(env_get IRONRAG_DB_MEMORY_LIMIT "${IWORK}/.env")" ] && echo yes)" "yes"
    # Any bash runtime error is prefixed with the script name regardless of
    # locale ("install.sh: line N:" / "install.sh: строка N:").
    if grep -aq 'install.sh:' "${IWORK}/session.log"; then
      fail "interactive: shell error in session ($(grep -am1 'install.sh:' "${IWORK}/session.log"))"
    else pass; fi
  else
    echo "  SKIP: pty harness (script) failed to run on this host"
  fi
  rm -rf "$IWORK"
else
  echo "  SKIP: util-linux 'script' not available — interactive path not exercised"
fi

echo "── integration: interactive wizard collects the admin trio (pseudo-tty) ──"
# Same pty layer: the operator answers login, email and password at the wizard
# and the generated .env must hold all three. Blank answers skip the optional
# bootstrap entirely (covered by the pty case above), so a partial trio cannot
# come from the interactive path either.
if command -v script >/dev/null 2>&1; then
  IWORK="$(mktemp -d)"
  cp "${ROOT_DIR}/docker-compose.yml" "${IWORK}/"
  cp "${ROOT_DIR}/.env.example"      "${IWORK}/"
  # Prompts, in order: profile, port, admin login, admin email, admin password,
  # review confirmation. Blank answers keep the default (review defaults to yes).
  printf '\n\nops-admin\n%s\n%s\n\n' "$PTY_ADMIN_EMAIL" "$PTY_ADMIN_PW" >"${IWORK}/answers.txt"
  if script -qec \
       "IRONRAG_INSTALL_SKIP_DEPLOY=1 IRONRAG_INSTALL_SKIP_DOWNLOAD=1 bash ${INSTALL_SH} --interactive local ${IWORK}" \
       /dev/null <"${IWORK}/answers.txt" >"${IWORK}/session.log" 2>&1; then
    check "interactive: admin trio complete" \
      "$(admin_trio_state "${IWORK}/.env")" "111"
    check "interactive: admin email verbatim" \
      "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL "${IWORK}/.env")" "$PTY_ADMIN_EMAIL"
    check "interactive: admin password verbatim" \
      "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD "${IWORK}/.env")" "$PTY_ADMIN_PW"
    if grep -aq 'install.sh:' "${IWORK}/session.log"; then
      fail "interactive admin: shell error in session ($(grep -am1 'install.sh:' "${IWORK}/session.log"))"
    else pass; fi
  else
    echo "  SKIP: pty harness (script) failed to run on this host"
  fi
  rm -rf "$IWORK"
else
  echo "  SKIP: util-linux 'script' not available — interactive admin path not exercised"
fi

echo "── integration: keep saved network settings unless explicitly changed ──"
WORK="$(mktemp -d)"
cp "$ROOT_DIR/docker-compose.yml" "$ROOT_DIR/.env.example" "$WORK/"
printf 'export IRONRAG_PORT = "19200" # published\nIRONRAG_FRONTEND_ORIGIN=https://docs.example.test\n' >"$WORK/.env"
run_install "$WORK"
check "re-run keeps quoted port and comment" "$(env_get IRONRAG_PORT "$WORK/.env")" '"19200" # published'
check "re-run keeps public origin" "$(env_get IRONRAG_FRONTEND_ORIGIN "$WORK/.env")" "https://docs.example.test"
plan="$(bash "$INSTALL_SH" --non-interactive --plan-only local "$WORK" 2>&1)"
check "plan uses saved port" "$(grep -c 'Port: 19200$' <<<"$plan")" "1"
IRONRAG_PORT=18123 run_install "$WORK"
check "exported port beats saved port" "$(env_get IRONRAG_PORT "$WORK/.env")" "18123"
check "port change keeps public origin" "$(env_get IRONRAG_FRONTEND_ORIGIN "$WORK/.env")" "https://docs.example.test"
env_file_set IRONRAG_FRONTEND_ORIGIN 'http://127.0.0.1:18123,http://localhost:18123' "$WORK/.env"
run_install "$WORK" --port 19201
check "old local pair follows new port" "$(env_get IRONRAG_FRONTEND_ORIGIN "$WORK/.env")" \
  'http://127.0.0.1:19201,http://localhost:19201'
env_file_set IRONRAG_FRONTEND_ORIGIN 'http://127.0.0.1:8080,http://localhost:8080' "$WORK/.env"
run_install "$WORK" --port 19202
check "independent local pair is not managed" "$(env_get IRONRAG_FRONTEND_ORIGIN "$WORK/.env")" \
  'http://127.0.0.1:8080,http://localhost:8080'
cp "$WORK/.env" "$WORK/before"
for invalid in '' 0 65536 '80:90' '12a' $'80\nOTHER=value'; do
  run_install "$WORK" "--port=$invalid"
  check "invalid port exits 2" "$?" "2"
done
check "invalid ports do not change .env" "$(cmp -s "$WORK/before" "$WORK/.env" && echo same)" same
rm -rf "$WORK"

echo "── integration: rejected configuration never commits a generated key ──"
WORK="$(mktemp -d)"
cp "$ROOT_DIR/docker-compose.yml" "$ROOT_DIR/.env.example" "$WORK/"
printf 'IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64=invalid!\n' >"$WORK/.env"
cp "$WORK/.env" "$WORK/before"
run_install "$WORK"
check "invalid saved provider map exits 2" "$?" "2"
check "failed key backfill leaves .env unchanged" "$(cmp -s "$WORK/before" "$WORK/.env" && echo same)" same
printf 'export IRONRAG_ARBITRARY_API_KEY = obsolete\n' >"$WORK/.env"
run_install "$WORK"
check "exported provider-specific assignment is rejected" "$?" "2"
printf "NOTE='multiline\nIRONRAG_ARBITRARY_API_KEY=not-an-assignment\nend'\n" >"$WORK/.env"
run_install "$WORK"
check "embedded provider-key text is not an assignment" "$?" "0"
printf "IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN=admin\nIRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD=''\n" >"$WORK/.env"
run_install "$WORK"
check "existing incomplete admin trio is refused" "$?" "3"
check "no staged file after failed validation" "$(find "$WORK" -maxdepth 1 -name '.env.next.*' -print -quit)" ""
rm -rf "$WORK"

# ── resolve_value precedence: flag > env > prompt-default (sourced). ─────────
echo "── resolve_value: flag > env > default ──"
# INTERACTIVE is read by the sourced resolve_value/ask helpers (dynamic scope),
# so shellcheck cannot see the use from here.
# shellcheck disable=SC2034
INTERACTIVE=0
resolve_value RV "flagval" "envval" "p" "defval"; check "flag wins"     "$RV" "flagval"
resolve_value RV ""        "envval" "p" "defval"; check "env when no flag" "$RV" "envval"
resolve_value RV ""        ""       "p" "defval"; check "default when none" "$RV" "defval"
# Secret path has no flag tier: env wins, else default (no prompt with no TTY).
resolve_secret RS "envsec" "p" "defsec"; check "secret env wins" "$RS" "envsec"
resolve_secret RS ""       "p" "defsec"; check "secret default"  "$RS" "defsec"

# ── --help exits 0 and documents every flag + env var. ──────────────────────
echo "── --help: exits 0 and lists every option ──"
HELP_OUT="$(bash "$INSTALL_SH" --help 2>&1)"; check "--help exit 0" "$?" "0"
for tok in \
  "--non-interactive" "--interactive" "--port" "--profile" "--admin-login" \
  "--admin-email" \
  "--plan-only" "--recompute-resources" "--reset-volumes" "--help" \
  "IRONRAG_PORT" "IRONRAG_PROFILE" "IRONRAG_ADMIN_LOGIN" "IRONRAG_ADMIN_EMAIL" \
  "IRONRAG_ADMIN_PASSWORD" \
  "IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64" \
  "precedence"
do
  case "$HELP_OUT" in
    *"$tok"*) pass ;;
    *) fail "--help omits ${tok}" ;;
  esac
done

# ── Undocumented aliases are rejected rather than silently retained. ─────────
echo "── removed aliases are rejected ──"
bash "$INSTALL_SH" --dry-run </dev/null >/dev/null 2>&1; check "--dry-run -> 2" "$?" "2"

# ── A value-taking flag with no operand must error (exit 2), not eat the next flag. ──
echo "── flag-needs-value guard ──"
bash "$INSTALL_SH" --port </dev/null >/dev/null 2>&1; check "--port without value -> 2" "$?" "2"
bash "$INSTALL_SH" --port --yes </dev/null >/dev/null 2>&1; check "--port then flag -> 2" "$?" "2"

# ── Non-interactive, env-var-driven full flow completes and writes answers. ──
echo "── integration: non-interactive env-var answers complete the flow ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
# Fresh .env; every answer is supplied via env (no flags), with no TTY. The
# synthetic values exercise the verbatim atomic .env write and log redaction.
ENV_PROVIDER_PLAINTEXT='plaintext-$#-leak-marker' # pragma: allowlist secret  (synthetic)
ENV_PROVIDER_KEYS_JSON_B64="$(encode_provider_map "{\"unseen-gateway7\":\"${ENV_PROVIDER_PLAINTEXT}\"}")" # pragma: allowlist secret  (synthetic)
IRONRAG_NONINTERACTIVE=1 \
IRONRAG_INSTALL_SKIP_DOWNLOAD=1 \
IRONRAG_INSTALL_SKIP_DEPLOY=1 \
IRONRAG_PORT=18123 \
IRONRAG_PROFILE=small \
IRONRAG_ADMIN_LOGIN=root \
IRONRAG_ADMIN_EMAIL="$ENV_ADMIN_EMAIL" \
IRONRAG_ADMIN_PASSWORD="$ENV_ADMIN_PW" \
IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64="$ENV_PROVIDER_KEYS_JSON_B64" \
  bash "$INSTALL_SH" local "$WORK" </dev/null >"${WORK}/install.log" 2>&1
check "env-driven run exit 0" "$?" "0"
check "installer never prints encoded provider map" \
  "$(grep -Fq -- "$ENV_PROVIDER_KEYS_JSON_B64" "${WORK}/install.log" && echo leaked || echo clean)" "clean"
check "installer never prints provider plaintext" \
  "$(grep -Fq -- "$ENV_PROVIDER_PLAINTEXT" "${WORK}/install.log" && echo leaked || echo clean)" "clean"
check "env port written"      "$(env_get IRONRAG_PORT "${WORK}/.env")" "18123"
# small profile -> db mem 2048M (compute_plan calibration above).
check "env profile applied"   "$(env_get IRONRAG_DB_MEMORY_LIMIT "${WORK}/.env")" "2048M"
check "env provider cap applied" "$(env_get IRONRAG_PROVIDER_CONCURRENCY_MAX_OUTBOUND "${WORK}/.env")" "12"
check "env provider reserve applied" "$(env_get IRONRAG_PROVIDER_CONCURRENCY_QUERY_RESERVED "${WORK}/.env")" "3"
check "env admin login"       "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN "${WORK}/.env")" "root"
check "env admin email"       "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL "${WORK}/.env")" "$ENV_ADMIN_EMAIL"
check "env admin password"    "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD "${WORK}/.env")" "$ENV_ADMIN_PW"
check "generated .env carries the complete admin trio" "$(admin_trio_state "${WORK}/.env")" "111"
check "installer never prints admin password" \
  "$(grep -Fq -- "$ENV_ADMIN_PW" "${WORK}/install.log" && echo leaked || echo clean)" "clean"
check "env arbitrary provider key" \
  "$(env_get IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64 "${WORK}/.env")" "$ENV_PROVIDER_KEYS_JSON_B64"
check "frontend origin synced to port" \
  "$(env_get IRONRAG_FRONTEND_ORIGIN "${WORK}/.env")" \
  "http://127.0.0.1:18123,http://localhost:18123"
rm -rf "$WORK"

# ── Admin bootstrap: the wizard writes the API's complete triple, or nothing. ─
#
# `validate_ui_bootstrap_admin_settings` accepts login + email + password only
# as all-set or all-unset, and every role loads it, so a login written without
# its email leaves `startup` exiting non-zero and `wait_for_startup_authority`
# stopping the whole stack: the generated .env, not the prompt, is what the app
# later validates. A partial triple must therefore be refused before the staged
# .env is promoted.
echo "── integration: a partial admin triple is refused before .env is promoted ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
printf 'IRONRAG_PORT=19200\n' >"${WORK}/.env"
cp "$WORK/.env" "$WORK/before"
IRONRAG_NONINTERACTIVE=1 \
IRONRAG_INSTALL_SKIP_DOWNLOAD=1 \
IRONRAG_INSTALL_SKIP_DEPLOY=1 \
IRONRAG_ADMIN_LOGIN=ops-admin \
IRONRAG_ADMIN_PASSWORD="$ENV_ADMIN_PW" \
  bash "$INSTALL_SH" local "$WORK" </dev/null >"${WORK}/install.log" 2>&1
check "login+password without email exits 3" "$?" "3"
check "refused partial trio keeps .env byte-identical" "$(cmp -s "$WORK/before" "$WORK/.env" && echo same)" same
check "no admin trio written" "$(admin_trio_state "${WORK}/.env")" "000"
case "$(cat "${WORK}/install.log")" in
  *IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL*) pass ;;
  *) fail "the refusal must name the missing bootstrap field; got [$(cat "${WORK}/install.log")]" ;;
esac
rm -rf "$WORK"

# A re-run that re-enters only the login keeps the stored email/password and the
# resulting .env is still a complete trio, so it must not be refused.
echo "── integration: re-entering the login keeps a complete stored trio ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
{
  printf 'IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN=ops-admin\n'
  printf 'IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL=%s\n' "$ENV_ADMIN_EMAIL"
  printf 'IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD=%s\n' "$ENV_ADMIN_PW"
} >"${WORK}/.env" # pragma: allowlist secret (synthetic)
IRONRAG_NONINTERACTIVE=1 \
IRONRAG_INSTALL_SKIP_DOWNLOAD=1 \
IRONRAG_INSTALL_SKIP_DEPLOY=1 \
IRONRAG_ADMIN_LOGIN=ops-admin-renamed \
  bash "$INSTALL_SH" local "$WORK" </dev/null >"${WORK}/install.log" 2>&1
check "login-only re-run exit 0" "$?" "0"
check "login re-entered"      "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN "${WORK}/.env")" "ops-admin-renamed"
check "stored email kept"     "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL "${WORK}/.env")" "$ENV_ADMIN_EMAIL"
check "stored password kept"  "$(env_get IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD "${WORK}/.env")" "$ENV_ADMIN_PW"
check "re-run keeps a complete trio" "$(admin_trio_state "${WORK}/.env")" "111"
rm -rf "$WORK"

# ── Flag tier beats env tier for non-secret values. ─────────────────────────
echo "── integration: flag > env for --port / --profile ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
IRONRAG_NONINTERACTIVE=1 \
IRONRAG_INSTALL_SKIP_DOWNLOAD=1 \
IRONRAG_INSTALL_SKIP_DEPLOY=1 \
IRONRAG_PORT=18123 IRONRAG_PROFILE=micro \
  bash "$INSTALL_SH" --port 18999 --profile=large local "$WORK" </dev/null >/dev/null 2>&1
check "flag port beats env"    "$(env_get IRONRAG_PORT "${WORK}/.env")" "18999"
# large profile -> db mem 8192M, beating env's micro (1024M).
check "flag profile beats env" "$(env_get IRONRAG_DB_MEMORY_LIMIT "${WORK}/.env")" "8192M"
rm -rf "$WORK"

# ── No TTY on stdin auto-selects non-interactive (no flag, no env override). ──
echo "── integration: non-TTY stdin auto non-interactive ──"
WORK="$(mktemp -d)"
cp "${ROOT_DIR}/docker-compose.yml" "${WORK}/docker-compose.yml"
cp "${ROOT_DIR}/.env.example"      "${WORK}/.env.example"
# Deliberately do NOT pass --non-interactive / IRONRAG_NONINTERACTIVE: stdin is
# /dev/null (no TTY), so open_tty fails and the script must not hang on a prompt.
IRONRAG_INSTALL_SKIP_DOWNLOAD=1 IRONRAG_INSTALL_SKIP_DEPLOY=1 \
  bash "$INSTALL_SH" local "$WORK" </dev/null >"${WORK}/out.log" 2>&1
check "non-TTY run exit 0" "$?" "0"
case "$(cat "${WORK}/out.log")" in
  *"Non-interactive mode"*) pass ;;
  *) fail "non-TTY run did not announce non-interactive mode" ;;
esac
check "non-TTY wrote default port" "$(env_get IRONRAG_PORT "${WORK}/.env")" "19000"
rm -rf "$WORK"

echo "── integration: volume reset only after validation and confirmation ──"
WORK="$(mktemp -d)"
cp "$ROOT_DIR/docker-compose.yml" "$ROOT_DIR/.env.example" "$WORK/"
REAL_MV="$(command -v mv)"; export REAL_MV
mkdir -p "$WORK/bin"
cat >"$WORK/bin/mv" <<'MV'
#!/usr/bin/env bash
set -eu
for dest in "$@"; do :; done
if [ "$dest" = "${TEST_DIR}/.env" ] && [ "${FAIL_LIVE_MV:-0}" = 1 ]; then
  echo "test mv: simulated failure" >&2
  exit 13
fi
if [ "$dest" = "${TEST_DIR}/.env" ] && [ "${SIGNAL_GROUP_TERM:-0}" = 1 ]; then
  own="$(ps -o pgid= -p $$ | tr -d ' ')"
  recorded="$(cat "${TEST_DIR}/pgid")"
  [ "$own" = "$recorded" ] || { echo "test mv: not in the recorded installer group" >&2; exit 91; }
  [ "$own" != "${HARNESS_PGID:-}" ] || { echo "test mv: refusing to signal the harness group" >&2; exit 92; }
  printf 'group\n' >"${TEST_DIR}/mv.ran"
  kill -TERM -- "-${own}"
fi
exec "$REAL_MV" "$@"
MV
chmod +x "$WORK/bin/mv" || exit 1
cat >"$WORK/docker" <<'DOCKER'
#!/usr/bin/env bash
set -eu
case "$*" in
  "compose version") ;;
  "compose "*" config --format json")
    if [ "${SIGNAL_CONFIG:-0}" = 1 ]; then kill -TERM "$(cat "${TEST_DIR}/pgid")"; fi
    [ "${CONFIG_RC:-0}" = 0 ] || exit "$CONFIG_RC"
    count=0
    [ ! -f "$TEST_DIR/config-count" ] || read -r count <"$TEST_DIR/config-count"
    count=$((count + 1))
    echo "$count" >"$TEST_DIR/config-count"
    if [ "$count" = 3 ]; then
      if [ "${RESTORE_ENV_FINAL_CONFIG:-0}" = 1 ]; then
        printf 'IRONRAG_PORT=19222\n' >"$TEST_DIR/.env"
      fi
      if [ "${VOLUME_CHANGE_FINAL_CONFIG:-0}" = 1 ]; then
        : >"$TEST_DIR/volume-changed"
      fi
    fi
    project="${CONFIG_PROJECT:-$COMPOSE_PROJECT_NAME}"
    printf '{"name":"%s","volumes":{"postgres_data":{"name":"%s"},"content_storage_data":{"name":"%s_content_storage_data"}},"services":{"postgres":{"volumes":[{"type":"volume","source":"%s","target":"/var/lib/postgresql"}]},"startup":{"volumes":[{"type":"volume","source":"content_storage_data","target":"/var/lib/ironrag/content-storage"}]},"backend":{"volumes":[{"type":"volume","source":"content_storage_data","target":"/var/lib/ironrag/content-storage"}]},"worker":{"volumes":[{"type":"volume","source":"content_storage_data","target":"/var/lib/ironrag/content-storage"}]}}}\n' \
      "$project" "${CONFIG_VOLUME:-${project}_postgres_data}" "$project" "${CONFIG_MOUNT:-postgres_data}" ;;
  "volume ls "*)
    if [ "${LOOKUP_RC:-0}" != 0 ]; then exit "$LOOKUP_RC"; fi
    if [ -f "$TEST_DIR/volume-changed" ]; then exit 0; fi
    if [ "${VOLUME_GONE:-0}" = 1 ] && [ -s "$LOG" ]; then exit 0; fi
    case "$*" in
      *'project=fixture '*'.volume=postgres_data '*)
        [ "${UNLABELED:-0}" = 1 ] || echo "${TEST_VOLUME:-fixture_postgres_data}" ;;
      *'name=^ironrag_postgres_data$'*) echo ironrag_postgres_data ;;
      *'name=^fixture_postgres_data$'*) echo fixture_postgres_data ;;
    esac ;;
  "volume inspect "*) echo "${VOLUME_LABELS-null}" ;;
  "compose "*" pull")
    echo pull >>"$LOG"
    if [ "${CONCURRENT_EDIT:-0}" = 1 ]; then echo IRONRAG_PORT=19001 >"$TEST_DIR/.env"; fi
    exit "${PULL_RC:-0}" ;;
  "volume rm "*)
    echo "$*" >>"$LOG"
    if [ "${SIGNAL_INSTALLER_TERM:-0}" = 1 ]; then
      kill -TERM "$(cat "${TEST_DIR}/pgid")"
    fi ;;
  "compose "*" up "*|"compose "*" restart frontend"|"logs startup") ;;
  "compose "*" ps -a -q startup") echo startup ;;
  "inspect startup "*) echo 'exited|0|0' ;;
  *) exit 99 ;;
esac
DOCKER
chmod +x "$WORK/docker" || exit 1
deploy_fixture() (
  export PATH="$WORK/bin:$WORK:$PATH" LOG="$WORK/actions" TEST_DIR="$WORK"
  [ "$(command -v docker)" = "$WORK/docker" ] || exit 99
  export COMPOSE_PROJECT_NAME="${TEST_PROJECT:-fixture}" IRONRAG_INSTALL_SKIP_DOWNLOAD=1
  export IRONRAG_INSTALL_SKIP_DEPLOY="${TEST_SKIP_DEPLOY:-0}" IRONRAG_DETECT_CPUS=4 IRONRAG_DETECT_MEM_MIB=8192
  : >"$LOG"
  rm -f "$WORK/config-count" "$WORK/volume-changed"
  if [ -n "${SIGNAL_FILE:-}" ]; then
    rm -f "$SIGNAL_FILE"
    if [ "${ISOLATE_GROUP:-0}" = 1 ]; then
      setsid --wait bash -c 'printf "%s\n" "$$" >"$1"; shift; exec "$@"' _ "$SIGNAL_FILE" \
        bash "$INSTALL_SH" --non-interactive local "$WORK" "$@" </dev/null
    else
      bash -c 'printf "%s\n" "$$" >"$1"; shift; exec "$@"' _ "$SIGNAL_FILE" \
        bash "$INSTALL_SH" --non-interactive local "$WORK" "$@" </dev/null
    fi
  elif [ "${REVIEW:-0}" = 1 ]; then
    printf '\n%s\n' "$ANSWER" | script -qec \
      "bash '$INSTALL_SH' --interactive local '$WORK' --profile small --port 19200 --reset-volumes" /dev/null
  else
    bash "$INSTALL_SH" --non-interactive local "$WORK" "$@" </dev/null
  fi
) >"$WORK/install.log" 2>&1
check_uncommitted() {
  check "$1: no new .env" "$([ ! -e "$WORK/.env" ] && echo absent)" absent
  check "$1: no reset" "$(grep -c '^volume rm ' "$WORK/actions")" 0
  check "$1: no stage" "$(find "$WORK" -maxdepth 1 -name '.env.next.*' -print -quit)" ""
}
deploy_fixture
check "existing volume without reset stops installation" "$?" 1
check_uncommitted "default guard"
IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64='invalid!' deploy_fixture --reset-volumes
check "invalid provider map before reset" "$?" 2
check_uncommitted "provider error"
deploy_fixture --admin-login admin --reset-volumes
check "partial administrator before reset" "$?" 3
check_uncommitted "admin error"
deploy_fixture --admin-email test@example.test --reset-volumes
check "missing admin login before reset" "$?" 3
check_uncommitted "missing admin login"
SIGNAL_CONFIG=1 SIGNAL_FILE="$WORK/pgid" deploy_fixture --reset-volumes
check "interrupted fresh install" "$?" 143
check_uncommitted TERM
rm -f "$WORK/pgid"
CONFIG_RC=1 deploy_fixture --reset-volumes
check "invalid Compose plan" "$?" 2
check_uncommitted "Compose error"
LOOKUP_RC=1 deploy_fixture --reset-volumes
check "volume lookup failed" "$?" 1
check_uncommitted "volume lookup"
TEST_VOLUME=other_postgres_data deploy_fixture --reset-volumes
check "wrong physical volume" "$?" 1
check_uncommitted "custom volume"
CONFIG_VOLUME=other_postgres_data deploy_fixture --reset-volumes
check "resolved custom volume stops reset" "$?" 1
check_uncommitted "resolved custom volume"
CONFIG_MOUNT=other_data deploy_fixture --reset-volumes
check "unexpected data mount stops reset" "$?" 2
check_uncommitted "unexpected data mount"
CONFIG_PROJECT=second deploy_fixture --reset-volumes
check "resolved project does not reset directory project" "$?" 0
check "resolved project leaves foreign volume alone" "$(cat "$WORK/actions")" pull
rm -f "$WORK/.env"
VOLUME_GONE=1 deploy_fixture --reset-volumes
check "volume list changed during pull" "$?" 1
check_uncommitted "changed volumes"
printf 'services: [invalid\n' >"$WORK/docker-compose.override.yml"
deploy_fixture --reset-volumes
check "invalid override rejected before fresh install" "$?" 1
check_uncommitted "custom Compose"
printf 'IRONRAG_PORT=19210\n' >"$WORK/.env"
cp "$WORK/.env" "$WORK/before"
deploy_fixture
check "invalid override rejected before upgrade" "$?" 1
check "invalid override preserves existing .env" "$(cmp -s "$WORK/before" "$WORK/.env" && echo same)" same
check "invalid override never deploys" "$(cat "$WORK/actions")" ""
rm -f "$WORK/.env"
rm -f "$WORK/docker-compose.override.yml"
TEST_PROJECT=ironrag deploy_fixture
check "unlabelled default volume" "$?" 1
check_uncommitted "unlabelled default project"
if command -v script >/dev/null 2>&1; then
  REVIEW=1 ANSWER='' deploy_fixture
  check "Enter refuses destructive reset" "$?" 1
  check "reset warning names exact volume" "$(grep -c 'permanently delete: fixture_postgres_data' "$WORK/install.log")" 1
  check_uncommitted "default answer"
  printf 'IRONRAG_PORT=19210\n' >"$WORK/.env"
  cp "$WORK/.env" "$WORK/before"
  REVIEW=1 ANSWER=n deploy_fixture
  check "cancel upgrade at review" "$?" 1
  check "cancel preserves missing key and saved settings" "$(cmp -s "$WORK/before" "$WORK/.env" && echo same)" same
  rm -f "$WORK/.env"
fi
PULL_RC=1 deploy_fixture --reset-volumes
check "image pull failure" "$?" 1
check_uncommitted "pull error"
CONCURRENT_EDIT=1 deploy_fixture --reset-volumes
check "concurrent .env creation stops reset" "$?" 1
check "new .env kept" "$(env_get IRONRAG_PORT "$WORK/.env")" 19001
check "no volume removal after concurrent edit" "$(cat "$WORK/actions")" pull
rm -f "$WORK/.env"
RESTORE_ENV_FINAL_CONFIG=1 deploy_fixture --reset-volumes
check "restored .env during final config stops apply" "$?" 13
check "restored .env survives" "$(env_get IRONRAG_PORT "$WORK/.env")" 19222
check "restored .env prevents volume reset" "$(cat "$WORK/actions")" pull
rm -f "$WORK/.env"
VOLUME_CHANGE_FINAL_CONFIG=1 deploy_fixture --reset-volumes
check "volume ownership changes during final config stop apply" "$?" 13
check_uncommitted "final volume change"
printf 'export COMPOSE_FILE="other.yml"\nIRONRAG_PORT=19210\n' >"$WORK/.env"
cp "$WORK/.env" "$WORK/before"
deploy_fixture
check "COMPOSE_FILE in existing .env blocks upgrade" "$?" 1
check "COMPOSE_FILE preserves existing .env" "$(cmp -s "$WORK/before" "$WORK/.env" && echo same)" same
check "COMPOSE_FILE prevents deployment" "$(cat "$WORK/actions")" ""
TEST_SKIP_DEPLOY=1 deploy_fixture
check "COMPOSE_FILE blocks offline .env replacement" "$?" 1
check "offline refusal preserves existing .env" "$(cmp -s "$WORK/before" "$WORK/.env" && echo same)" same
rm -f "$WORK/.env"
printf 'IRONRAG_PORT=19210\n' >"$WORK/.env"
RESTORE_ENV_FINAL_CONFIG=1 deploy_fixture
check "edited existing .env during final config stops apply" "$?" 13
check "edited existing .env survives" "$(env_get IRONRAG_PORT "$WORK/.env")" 19222
rm -f "$WORK/.env"
deploy_fixture --reset-volumes
check "validated explicit reset succeeds" "$?" 0
check "only the selected project is reset after pull" "$(cat "$WORK/actions")" $'pull\nvolume rm fixture_postgres_data'
check "new .env installed after reset" "$(env_get IRONRAG_PORT "$WORK/.env")" 19000
rm -f "$WORK/.env"
TEST_PROJECT=second deploy_fixture
check "a second installation ignores unlabelled default volumes" "$?" 0
check "no other project reset" "$(cat "$WORK/actions")" pull
rm -f "$WORK/.env"
UNLABELED=1 deploy_fixture --reset-volumes
check "unlabelled volume for non-default project stops reset" "$?" 1
check_uncommitted "unlabelled non-default volume"
UNLABELED=1 deploy_fixture
check "unlabelled non-default volume without reset stops" "$?" 1
check_uncommitted "unlabelled non-default volume, no reset"
TEST_PROJECT=ironrag VOLUME_LABELS='{"com.docker.compose.project":"other"}' deploy_fixture --reset-volumes
check "foreign labels on default volume stop reset" "$?" 1
check_uncommitted "foreign-labelled default volume"
TEST_PROJECT=ironrag VOLUME_LABELS='' deploy_fixture --reset-volumes
check "missing inspection output stops reset" "$?" 1
check_uncommitted "unknown labels"
TEST_PROJECT=ironrag deploy_fixture --reset-volumes
check "unlabelled default volume cannot be reset" "$?" 1
check_uncommitted "unlabelled default volume"
SIGNAL_INSTALLER_TERM=1 SIGNAL_FILE="$WORK/pgid" deploy_fixture --reset-volumes
check "TERM to installer during volume rm exits 143" "$?" 143
check "reset applied before deferred exit" "$(cat "$WORK/actions")" $'pull\nvolume rm fixture_postgres_data'
check "deferred TERM still installs the new .env" "$(env_get IRONRAG_PORT "$WORK/.env")" 19000
check "parent logged the deferred signal" "$(grep -c 'Interrupted after the volume reset' "$WORK/install.log")" 1
check "deferred TERM leaves no stage" "$(find "$WORK" -maxdepth 1 -name '.env.next.*' -print -quit)" ""
rm -f "$WORK/.env" "$WORK/pgid"
if command -v setsid >/dev/null 2>&1; then
  HARNESS_PGID="$(ps -o pgid= -p $$ | tr -d ' ')"; export HARNESS_PGID
  rm -f "$WORK/mv.ran" "$WORK/pgid"
  SIGNAL_GROUP_TERM=1 SIGNAL_FILE="$WORK/pgid" ISOLATE_GROUP=1 deploy_fixture --reset-volumes
  check "group TERM during .env replacement exits 143" "$?" 143
  check "installer ran in an isolated process group" "$([ "$(cat "$WORK/pgid")" != "$HARNESS_PGID" ] && echo isolated)" isolated
  check "replacement ran in the isolated group" "$([ -s "$WORK/mv.ran" ] && echo yes)" yes
  check "group TERM still applies the new .env" "$(env_get IRONRAG_PORT "$WORK/.env")" 19000
  check "parent logged the deferred group signal" "$(grep -c 'Interrupted after the volume reset' "$WORK/install.log")" 1
  check "group TERM reset applied" "$(cat "$WORK/actions")" $'pull\nvolume rm fixture_postgres_data'
  check "group TERM leaves no stage" "$(find "$WORK" -maxdepth 1 -name '.env.next.*' -print -quit)" ""
  rm -f "$WORK/.env" "$WORK/pgid" "$WORK/mv.ran"
fi
FAIL_LIVE_MV=1 deploy_fixture --reset-volumes
check "failed .env replacement exits 12" "$?" 12
check "failed replacement removed the reset volume" "$(cat "$WORK/actions")" $'pull\nvolume rm fixture_postgres_data'
check "failed replacement installs no live .env" "$([ ! -e "$WORK/.env" ] && echo absent)" absent
kept_stage="$(find "$WORK" -maxdepth 1 -name '.env.next.*' -print -quit)"
check "failed replacement keeps the prepared .env" "$([ -n "$kept_stage" ] && [ -f "$kept_stage/.env" ] && echo kept)" kept
check "failure names the kept file" "$(grep -c "prepared file is kept at" "$WORK/install.log")" 1
[ -n "$kept_stage" ] && rm -rf "$kept_stage"
TEST_SKIP_DEPLOY=1 deploy_fixture --reset-volumes
check "skip-deploy offline preparation succeeds" "$?" 0
check "skip-deploy writes .env" "$(env_get IRONRAG_PORT "$WORK/.env")" 19000
check "skip-deploy never removes volumes" "$(grep -c '^volume rm ' "$WORK/actions")" 0
check "skip-deploy warns the reset is skipped" "$(grep -c 'Skipping the volume reset' "$WORK/install.log")" 1
rm -f "$WORK/.env"
rm -rf "$WORK"

# ── Report ──
echo ""
echo "──────────────────────────────────────────"
echo "install.sh wizard tests: ${PASS} passed, ${FAIL} failed"
[ "$FAIL" -eq 0 ]
