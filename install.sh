#!/usr/bin/env bash
set -euo pipefail

# ============================================================================
# IronRAG installer / updater.
#
# Interactive setup wizard by default; fully scriptable for CI / Ansible.
#
#   curl -fsSL https://raw.githubusercontent.com/mlimarenko/IronRAG/master/install.sh | bash
#
# The wizard recommends a resource profile and asks for a port and optional
# administrator. Re-runs keep the saved port, custom origins, secrets and
# resource limits while advancing official image tags.
#
# Design constraints (do not regress):
#   * Single self-contained file — `curl | bash` ships only this script, so it
#     must run with no external TUI dependency (no gum/whiptail/dialog).
#   * `curl | bash` makes the script itself the shell's stdin, so prompts are
#     read from /dev/tty (fd 3), never from stdin. No TTY => non-interactive.
#   * The arg/env contract is stable: `install.sh [VERSION] [INSTALL_DIR]` plus
#     IRONRAG_PORT / IRONRAG_RESET_VOLUMES / … keep working unchanged.
#   * .env is rewritten atomically (temp + mv, never sed -i) and provider
#     secrets are asserted byte-identical after every write.
#   * Official IronRAG image pins are upgraded to the selected release tag on
#     re-run; custom image overrides are preserved.
#
# Flags:
#   -y, --yes, --non-interactive   Never prompt; use flags / env / existing .env / defaults.
#       --interactive              Force the wizard even if no TTY is detected.
#       --port <p>                 Published HTTP port (also IRONRAG_PORT).
#       --profile <name>           Resource profile micro|small|medium|large
#                                  (also IRONRAG_PROFILE). Default: auto from host RAM.
#       --admin-login <name>       Bootstrap admin login (also IRONRAG_ADMIN_LOGIN).
#       --admin-email <address>    Bootstrap admin email (also IRONRAG_ADMIN_EMAIL).
#                                  The API takes the admin bootstrap only as a
#                                  login + email + password triple, so login and
#                                  email are asked together and the password
#                                  (env only) completes them.
#       --plan-only                Detect + size + print the plan; write nothing,
#                                  deploy nothing, touch no network. Great for review.
#       --recompute-resources      On a re-run, recompute resource caps from the host
#                                  even if the existing .env already pins them.
#       --reset-volumes            Same as IRONRAG_RESET_VOLUMES=1 (wipe stale data
#                                  volumes when minting a fresh .env).
#   -h, --help                     Show this help.
#
# Answer precedence (so the same install is reproducible from CI / Ansible):
#   non-secret values  flag  >  env  >  interactive prompt / existing .env  >  default
#   secret values      env   >  existing .env  >  interactive prompt        >  skip
#
# Secrets (admin password, provider API keys) are intentionally NOT accepted as
# flags: argv is visible to other processes (`ps`, /proc/<pid>/cmdline) and leaks
# into shell history and CI logs. Pass them via environment variables or a
# pre-seeded .env instead — e.g. IRONRAG_ADMIN_PASSWORD or
# IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64.
#
# Test seams (used by docker/install_wizard.test.sh; harmless in production):
#   IRONRAG_INSTALL_SOURCE_ONLY=1  Define functions but do not run main (for sourcing).
#   IRONRAG_DETECT_CPUS / IRONRAG_DETECT_MEM_MIB  Override host detection.
#   IRONRAG_INSTALL_SKIP_DOWNLOAD=1  Reuse the docker-compose.yml + .env.example
#                                  already in INSTALL_DIR (offline / air-gapped re-run).
#   IRONRAG_INSTALL_SKIP_DEPLOY=1  Do everything except `docker compose pull/up`.
# ============================================================================

REPOSITORY="${IRONRAG_GITHUB_REPOSITORY:-mlimarenko/IronRAG}"
DEFAULT_PORT="${IRONRAG_DEFAULT_PORT:-19000}"
OFFICIAL_BACKEND_IMAGE="pipingspace/ironrag-backend"
OFFICIAL_FRONTEND_IMAGE="pipingspace/ironrag-frontend"

PROVIDER_API_KEYS_JSON_B64_ENV="IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64"
PROVIDER_KEYS=("${PROVIDER_API_KEYS_JSON_B64_ENV}")
# Machine secrets that are minted once and must survive every re-run.
SECRET_KEYS=(
  IRONRAG_POSTGRES_PASSWORD
  IRONRAG_BOOTSTRAP_TOKEN
  IRONRAG_CREDENTIAL_MASTER_KEY
  IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD
  IRONRAG_UI_BOOTSTRAP_ADMIN_API_TOKEN
)

# A private directory on the installation filesystem also contains interrupted
# writes to the staged .env. Only a complete file can replace the live one.
IRONRAG_INSTALL_STAGE=""
cleanup_env_stage() {
  if [ -n "$IRONRAG_INSTALL_STAGE" ]; then
    rm -rf -- "$IRONRAG_INSTALL_STAGE"
    IRONRAG_INSTALL_STAGE=""
  fi
}

install_env_cleanup_traps() {
  trap cleanup_env_stage EXIT
  trap 'exit 129' HUP
  trap 'cleanup_env_stage; exit 130' INT
  trap 'cleanup_env_stage; exit 143' TERM
}

# ─── Output helpers ─────────────────────────────────────────────────────────
# Colour only when fd 1 is a terminal and NO_COLOR is unset. ASCII-safe always.
setup_colors() {
  USE_COLOR=0
  if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-dumb}" != "dumb" ]; then
    USE_COLOR=1
  fi
  if [ "$USE_COLOR" = "1" ]; then
    C_RESET=$'\033[0m'; C_BOLD=$'\033[1m'; C_DIM=$'\033[2m'
    C_RED=$'\033[31m'; C_GREEN=$'\033[32m'; C_YELLOW=$'\033[33m'
    C_BLUE=$'\033[34m'; C_CYAN=$'\033[36m'
  else
    C_RESET=""; C_BOLD=""; C_DIM=""
    C_RED=""; C_GREEN=""; C_YELLOW=""; C_BLUE=""; C_CYAN=""
  fi
}

hr() { printf '%s\n' "${C_DIM}────────────────────────────────────────────────────────────${C_RESET}"; }
say() { printf '%s\n' "$*"; }
info() { printf '%s\n' "${C_CYAN}•${C_RESET} $*"; }
ok() { printf '%s\n' "${C_GREEN}✓${C_RESET} $*"; }
warn() { printf '%s\n' "${C_YELLOW}!${C_RESET} $*" >&2; }
err() { printf '%s\n' "${C_RED}error:${C_RESET} $*" >&2; }

banner() {
  hr
  printf '%s\n' "  ${C_BOLD}${C_BLUE}IronRAG${C_RESET} ${C_DIM}installer${C_RESET}"
  printf '%s\n' "  ${C_DIM}grounded answers over your own documents${C_RESET}"
  hr
}

# step <title> — interactive-only "Step i/N · title" header so the wizard reads
# as a progressing flow. Silent when non-interactive (scripted runs stay terse).
# Relies on STEP_NUM / STEP_TOTAL globals seeded in run_main.
step() {
  STEP_NUM=$(( STEP_NUM + 1 ))
  [ "${INTERACTIVE:-1}" = "1" ] || return 0
  printf '%s\n' "${C_BOLD}${C_BLUE}Step ${STEP_NUM}/${STEP_TOTAL}${C_RESET} ${C_DIM}·${C_RESET} ${C_BOLD}$*${C_RESET}"
}

# ─── Interactivity / TTY resolution ─────────────────────────────────────────
# curl|bash makes stdin the script, so [ -t 0 ] is false even on a real
# terminal. We instead open /dev/tty on fd 3: if that succeeds we can prompt
# (covers both `./install.sh` and the piped form); if not, run non-interactive.
TTY_FD_OPEN=0
open_tty() {
  TTY_FD_OPEN=0
  # /dev/tty may be a real device node yet still fail to open with ENXIO when
  # the process has no controlling terminal (e.g. some CI / nohup contexts), so
  # `[ -r /dev/tty ]` is not reliable — we must attempt the open. A bare
  # `exec 3</dev/tty` whose redirect fails would EXIT a non-interactive shell
  # and leak the OS error, so probe inside a subshell first (its failure stays
  # contained and `2>/dev/null` hides the message); only open for real once the
  # probe proved it works.
  if ( exec 3</dev/tty ) 2>/dev/null; then
    exec 3</dev/tty
    TTY_FD_OPEN=1
  fi
}

# A closed terminal is not an empty answer to a confirmation prompt.
tty_read() {
  local __var="$1" __line=""
  [ "$TTY_FD_OPEN" = "1" ] && IFS= read -r -u 3 __line 2>/dev/null || return 1
  printf -v "$__var" '%s' "$__line"
}

tty_read_secret() {
  local __var="$1" __line=""
  if [ "$TTY_FD_OPEN" = "1" ]; then
    IFS= read -r -s -u 3 __line 2>/dev/null || __line=""
    printf '\n' >/dev/tty 2>/dev/null || true
  fi
  printf -v "$__var" '%s' "$__line"
}

# ask <var> <prompt> <default>  — sets <var>; Enter accepts the default.
# All internals are __-prefixed: bash uses dynamic scope, so a plain local
# named `reply` here would SHADOW a caller that passes the var name "reply",
# silently writing our local instead of theirs (an unbound-variable crash
# under `set -u`). The __ prefix guarantees no collision with caller names.
ask() {
  local __var="$1" __prompt="$2" __default="$3" __reply=""
  if [ "$INTERACTIVE" != "1" ]; then
    printf -v "$__var" '%s' "$__default"
    return
  fi
  if [ -n "$__default" ]; then
    printf '%s %s[%s]%s ' "$__prompt" "$C_DIM" "$__default" "$C_RESET" >/dev/tty 2>/dev/null || true
  else
    printf '%s %s[skip]%s ' "$__prompt" "$C_DIM" "$C_RESET" >/dev/tty 2>/dev/null || true
  fi
  tty_read __reply
  printf -v "$__var" '%s' "${__reply:-$__default}"
}

# ask_secret <var> <prompt> <default>  — silent; Enter keeps the default.
ask_secret() {
  local __var="$1" __prompt="$2" __default="$3" __reply="" __hint="skip"
  if [ "$INTERACTIVE" != "1" ]; then
    printf -v "$__var" '%s' "$__default"
    return
  fi
  [ -n "$__default" ] && __hint="keep current"
  printf '%s %s[%s]%s ' "$__prompt" "$C_DIM" "$__hint" "$C_RESET" >/dev/tty 2>/dev/null || true
  tty_read_secret __reply
  printf -v "$__var" '%s' "${__reply:-$__default}"
}

# ask_yes_no <prompt> <default y|n> -> returns 0 for yes, 1 for no.
ask_yes_no() {
  local prompt="$1" default="$2" reply=""
  if [ "$INTERACTIVE" != "1" ]; then
    [ "$default" = "y" ]
    return
  fi
  local hint="y/N"; [ "$default" = "y" ] && hint="Y/n"
  printf '%s %s[%s]%s ' "$prompt" "$C_DIM" "$hint" "$C_RESET" >/dev/tty 2>/dev/null || true
  tty_read reply || return 1
  reply="${reply:-$default}"
  case "$reply" in
    [Yy]*) return 0 ;;
    *) return 1 ;;
  esac
}

# ─── Value resolution (flag > env > prompt) ─────────────────────────────────
# One resolver so every prompt is answerable from automation. A flag value (read
# from parse_args into a FLAG_* var) wins outright — even with a TTY — so a
# scripted `--port 8080` is honoured the same way interactive and non-interactive.
# With no flag/env value we fall through to ask(), which itself falls back to the
# supplied default when non-interactive. Secrets use resolve_secret (no flag tier,
# silent prompt) so they never travel through argv.

# resolve_value <out_var> <flag_value> <env_value> <prompt> <default>
resolve_value() {
  local __out="$1" __flag="$2" __env="$3" __prompt="$4" __default="$5" __tmp=""
  if [ -n "$__flag" ]; then
    printf -v "$__out" '%s' "$__flag"; return
  fi
  if [ -n "$__env" ]; then
    printf -v "$__out" '%s' "$__env"; return
  fi
  ask __tmp "$__prompt" "$__default"
  printf -v "$__out" '%s' "$__tmp"
}

# resolve_secret <out_var> <env_value> <prompt> <default>
# Secret path: env wins, else prompt (silent), else default. No flag tier.
resolve_secret() {
  local __out="$1" __env="$2" __prompt="$3" __default="$4" __tmp=""
  if [ -n "$__env" ]; then
    printf -v "$__out" '%s' "$__env"; return
  fi
  ask_secret __tmp "$__prompt" "$__default"
  printf -v "$__out" '%s' "$__tmp"
}

# ─── External commands / download ───────────────────────────────────────────
require_command() {
  if ! command -v "$1" >/dev/null 2>&1; then
    err "required command not found: $1"
    exit 1
  fi
}

download() {
  local url="$1" destination="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$url" -o "$destination"; return
  fi
  if command -v wget >/dev/null 2>&1; then
    wget -qO "$destination" "$url"; return
  fi
  err "curl or wget is required"
  exit 1
}

resolve_release_tag() {
  local release_api_url="https://api.github.com/repos/${REPOSITORY}/releases/latest"
  local tags_api_url="https://api.github.com/repos/${REPOSITORY}/tags?per_page=100"
  local release_file tags_file release_tag tag_tag selected_tag
  release_file="$(mktemp)"
  tags_file="$(mktemp)"
  trap 'rm -f "$release_file" "$tags_file"' RETURN

  release_tag=""
  if download "$release_api_url" "$release_file"; then
    release_tag="$(extract_latest_release_tag_from_file "$release_file")"
  else
    warn "failed to query latest GitHub release from ${release_api_url}"
  fi

  tag_tag=""
  if download "$tags_api_url" "$tags_file"; then
    tag_tag="$(extract_latest_semver_tag_from_file "$tags_file")"
  else
    warn "failed to query GitHub tags from ${tags_api_url}"
  fi

  selected_tag="$(printf '%s\n%s\n' "$release_tag" "$tag_tag" | awk 'NF' | sort -V | tail -n 1)"
  if [ -z "$selected_tag" ]; then
    err "failed to resolve latest release tag from ${release_api_url} or ${tags_api_url}"
    exit 1
  fi
  if [ -n "$release_tag" ] && [ -n "$tag_tag" ] && [ "$selected_tag" != "$release_tag" ]; then
    warn "latest GitHub release is ${release_tag}, but latest stable tag is ${tag_tag}; using ${selected_tag}."
  fi
  printf '%s\n' "$selected_tag"
}

extract_latest_release_tag_from_file() {
  sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | head -n 1
}

extract_latest_semver_tag_from_file() {
  sed -n 's/.*"name":[[:space:]]*"\([^"]*\)".*/\1/p' "$1" \
    | grep -E '^v?[0-9]+\.[0-9]+\.[0-9]+$' \
    | sort -V \
    | tail -n 1 \
    || true
}

rand_hex_bytes() {
  local nbytes="${1:-24}" hex
  if command -v openssl >/dev/null 2>&1; then
    hex="$(openssl rand -hex "$nbytes")" || return 1
  else
    # Bound the read, not the output: an early pipe close fails under pipefail.
    hex="$(od -An -v -tx1 -N "$nbytes" /dev/urandom | tr -d '[:space:]')" || return 1
  fi
  if [ "${#hex}" -ne "$((nbytes * 2))" ] || [[ "$hex" == *[!0-9a-f]* ]]; then
    err "Failed to generate the requested number of random bytes."
    return 1
  fi
  printf '%s\n' "$hex"
}

# Normalized standard-base64 encoding of exactly 32 random bytes. The value is
# written directly to .env and never printed.
rand_credential_master_key() {
  if command -v openssl >/dev/null 2>&1; then
    openssl rand -base64 32 | tr -d '\n'; return
  fi
  head -c 32 /dev/urandom | base64 | tr -d '\n'
}

# ─── .env read / atomic write ───────────────────────────────────────────────
# Reject removed provider-specific env names without guessing an alias. The
# exact provider kind is data inside the JSON map and cannot be reconstructed
# safely from a normalized shell variable name.
validate_provider_key_name() {
  if [[ "$1" =~ ^IRONRAG_[A-Z][A-Z0-9_]*_API_KEY$ ]]; then
    err "$1 uses the removed provider-specific credential convention."
    err "move the exact catalog provider kind and credential into ${PROVIDER_API_KEYS_JSON_B64_ENV}; aliases are not guessed."
    return 2
  fi
}

validate_removed_provider_api_key_env_names() {
  local key
  env_assignments validate "" "$1" || return $?
  while IFS= read -r key; do
    validate_provider_key_name "$key" || return $?
  done < <(compgen -e)
}

# Validates and normalizes the provider map without ever placing its value
# in argv or diagnostics. Python is required only when an env-managed provider
# map is actually configured; users who configure credentials in the UI do not
# need it. Exact provider-kind keys are preserved, sorted, and duplicate keys
# fail closed.
normalize_provider_api_keys_b64() {
  local encoded_map="$1"
  [ -n "$encoded_map" ] || { printf ''; return 0; }
  if ! command -v python3 >/dev/null 2>&1; then
    err "python3 is required to validate ${PROVIDER_API_KEYS_JSON_B64_ENV}."
    return 2
  fi
  if ! printf '%s' "$encoded_map" | python3 -c '
import base64
import binascii
import json
import sys
import unicodedata

MAX_JSON_BYTES = 1_048_576
MAX_BASE64_BYTES = ((MAX_JSON_BYTES + 2) // 3) * 4
MAX_ENTRIES = 256
MAX_PROVIDER_KIND_BYTES = 128
MAX_CREDENTIAL_BYTES = 65_536

def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate key")
        result[key] = value
    return result

try:
    encoded = sys.stdin.read()
    if len(encoded.encode("utf-8")) > MAX_BASE64_BYTES:
        raise ValueError("encoded map is too large")
    decoded = base64.b64decode(encoded, validate=True)
    if len(decoded) > MAX_JSON_BYTES:
        raise ValueError("decoded map is too large")
    if base64.b64encode(decoded).decode("ascii") != encoded:
        raise ValueError("non-normalized base64")
    value = json.loads(decoded.decode("utf-8"), object_pairs_hook=unique_object)
    if not isinstance(value, dict):
        raise ValueError("not an object")
    if len(value) > MAX_ENTRIES:
        raise ValueError("too many entries")
    for provider_kind, api_key in value.items():
        if not isinstance(provider_kind, str) or not isinstance(api_key, str):
            raise ValueError("invalid entry type")
        if not provider_kind or len(provider_kind.encode("utf-8")) > MAX_PROVIDER_KIND_BYTES:
            raise ValueError("invalid provider kind length")
        if any(char.isspace() or unicodedata.category(char) == "Cc" for char in provider_kind):
            raise ValueError("invalid provider kind character")
        if len(api_key.encode("utf-8")) > MAX_CREDENTIAL_BYTES:
            raise ValueError("credential is too large")
    normalized_json = json.dumps(
        value, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")
    sys.stdout.write(base64.b64encode(normalized_json).decode("ascii"))
except (OSError, UnicodeError, ValueError, json.JSONDecodeError, TypeError, binascii.Error):
    raise SystemExit(2)
' 2>/dev/null; then
    err "${PROVIDER_API_KEYS_JSON_B64_ENV} must be normalized standard-base64 of a JSON object mapping exact provider kinds to string credentials."
    return 2
  fi
}

# Return the text after a closing quote without expanding or unescaping it.
env_quote_suffix() {
  local text="$1" quote="$2" i char escaped=0
  for (( i=0; i<${#text}; i++ )); do
    char="${text:i:1}"
    if [ "$escaped" = "1" ]; then
      escaped=0
    elif [ "$char" = '\' ]; then
      escaped=1
    elif [ "$char" = "$quote" ]; then
      printf '%s' "${text:i+1}"
      return
    fi
  done
  return 1
}

# Read, find or rewrite top-level assignments. Keep all other records verbatim,
# including continuation lines that happen to look like assignments.
env_assignments() {
  local action="$1" wanted="$2" source="$3" replacement="${4-}"
  local pattern='^[[:blank:]]*(export[[:blank:]]+)?([A-Za-z_][A-Za-z0-9_.-]*)[[:blank:]]*([=:][[:blank:]]*|$)'
  local line record='' name='' value='' quote='' rest='' suffix='' found=0 result=''
  [ -f "$source" ] || source=/dev/null
  [ -r "$source" ] || return 2
  while IFS= read -r line || [ -n "$line" ]; do
    if [ -n "$quote" ]; then
      record+=$'\n'"$line"
      value+=$'\n'"$line"
      rest="$line"
    else
      record="$line"
      name=""
      value=""
      if [[ "${line%$'\r'}" =~ $pattern ]]; then
        name="${BASH_REMATCH[2]}"
        value="${line:${#BASH_REMATCH[0]}}"
        case "${value:0:1}" in
          \"|\') quote="${value:0:1}"; rest="${value:1}" ;;
        esac
      elif ! [[ "$line" =~ ^[[:space:]]*(#.*)?$ ]]; then
        err "Unsupported .env record; keep one assignment per line."
        return 2
      fi
    fi

    if [ -n "$quote" ]; then
      suffix="$(env_quote_suffix "$rest" "$quote")" || continue
      if ! [[ "$suffix" =~ ^[[:space:]]*(#.*)?$ ]]; then
        err "Unsupported text after a quoted .env value; keep one assignment per line."
        return 2
      fi
      quote=""
    fi

    if [ "$action" = "validate" ]; then
      validate_provider_key_name "$name" || return $?
    elif [ "$name" = "$wanted" ]; then
      case "$action" in
        read) result="$value" ;;
        find) return 0 ;;
        write)
          if [ "$found" != "1" ]; then
            printf '%s=%s\n' "$wanted" "$replacement" || return
          fi
          ;;
      esac
      found=1
    elif [ "$action" = "write" ]; then
      printf '%s\n' "$record" || return
    fi
  done <"$source" || return

  if [ -n "$quote" ]; then
    err "Unterminated quoted .env value; refusing to edit the file."
    return 2
  fi
  case "$action" in
    read) printf '%s' "${result//$'\r'/}" ;;
    find) return 1 ;;
    write) [ "$found" = "1" ] || printf '%s=%s\n' "$wanted" "$replacement" ;;
  esac
}

# Raw value from the last matching assignment (empty if missing).
env_get() {
  env_assignments read "$1" "$2"
}

# Strip only the outer quotes and comments. Never evaluate .env as shell code.
env_literal() {
  local v suffix
  v="$(env_get "$1" "$2")" || return $?
  case "${v:0:1}" in
    \"|\')
      suffix="$(env_quote_suffix "${v:1}" "${v:0:1}")" || return 2
      v="${v:1:${#v}-${#suffix}-2}"
      ;;
    *)
      v="${v%%[[:blank:]]#*}"
      v="${v%"${v##*[![:blank:]]}"}"
      ;;
  esac
  printf '%s' "$v"
}

env_value_nonempty() {
  local v
  v="$(env_literal "$1" "$2")" || return $?
  [ -n "${v//[[:space:]]/}" ]
}

# Validate the merged file, including fields kept from the previous run.
require_admin_bootstrap_triple() {
  local env_file="$1" key missing="" present=0
  for key in \
    IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN \
    IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL \
    IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD
  do
    if env_value_nonempty "$key" "$env_file"; then
      present=1
    else
      missing="${missing}${missing:+ }${key}"
    fi
  done
  [ "$present" = 1 ] && [ -n "$missing" ] || return 0
  err "admin bootstrap must set login, email and password together (all three or none)."
  say "  Missing in .env: ${missing}" >&2
  say "  Set IRONRAG_ADMIN_LOGIN, IRONRAG_ADMIN_EMAIL and IRONRAG_ADMIN_PASSWORD, or omit all three to create the first account in the UI." >&2
  return 3
}

image_tag_for_version() {
  local version="$1"
  case "$version" in
    v[0-9]*|[0-9]*|latest)
      printf '%s\n' "$version"
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

is_mutable_official_image_pin() {
  local current="$1" image="$2"
  case "$current" in
    ""|"$image"|"$image":*|"docker.io/$image"|"docker.io/$image":*)
      case "$current" in
        *@sha256:*) return 1 ;;
        *) return 0 ;;
      esac
      ;;
  esac
  return 1
}

sync_release_image_pin() {
  local key="$1" image="$2" tag="$3" file="$4"
  local current desired
  current="$(env_literal "$key" "$file")"
  desired="${image}:${tag}"
  if is_mutable_official_image_pin "$current" "$image"; then
    if [ "$current" != "$desired" ]; then
      env_file_set "$key" "$desired" "$file"
      IRONRAG_IMAGE_PINS_UPDATED=1
    fi
  fi
}

sync_release_image_pins() {
  local file="$1" version="$2" tag
  IRONRAG_IMAGE_PINS_UPDATED=0
  if ! tag="$(image_tag_for_version "$version")"; then
    return 0
  fi
  sync_release_image_pin "IRONRAG_BACKEND_IMAGE" "$OFFICIAL_BACKEND_IMAGE" "$tag" "$file"
  sync_release_image_pin "IRONRAG_FRONTEND_IMAGE" "$OFFICIAL_FRONTEND_IMAGE" "$tag" "$file"
  IRONRAG_TARGET_IMAGE_TAG="$tag"
}

# Atomic, sed-free upsert: rebuild the file to a temp and mv it into place so a
# crash can never truncate a live .env, and so values containing & \ | (API
# keys, passwords) are written verbatim. Comments and blank lines are preserved.
env_file_set() {
  local key="$1" val="$2" file="$3"
  local tmp status
  tmp="$(mktemp "${file}.XXXXXX")"
  if env_assignments write "$key" "$file" "$val" >"$tmp"; then
    mv "$tmp" "$file"
  else
    status=$?
    rm -f -- "$tmp"
    return "$status"
  fi
}

# ─── Host detection ─────────────────────────────────────────────────────────
detect_cpus() {
  if [ -n "${IRONRAG_DETECT_CPUS:-}" ]; then printf '%s\n' "$IRONRAG_DETECT_CPUS"; return; fi
  local n=""
  if command -v nproc >/dev/null 2>&1; then n="$(nproc 2>/dev/null || true)"; fi
  if [ -z "$n" ] && command -v sysctl >/dev/null 2>&1; then n="$(sysctl -n hw.ncpu 2>/dev/null || true)"; fi
  printf '%s\n' "${n:-1}"
}

detect_mem_mib() {
  if [ -n "${IRONRAG_DETECT_MEM_MIB:-}" ]; then printf '%s\n' "$IRONRAG_DETECT_MEM_MIB"; return; fi
  local mib=""
  if [ -r /proc/meminfo ]; then
    local kb
    kb="$(sed -n 's/^MemTotal:[[:space:]]*\([0-9]*\).*/\1/p' /proc/meminfo 2>/dev/null | head -n1)"
    [ -n "$kb" ] && mib=$(( kb / 1024 ))
  fi
  if [ -z "$mib" ] && command -v sysctl >/dev/null 2>&1; then
    local bytes
    bytes="$(sysctl -n hw.memsize 2>/dev/null || true)"
    [ -n "$bytes" ] && mib=$(( bytes / 1024 / 1024 ))
  fi
  printf '%s\n' "${mib:-2048}"
}

# Pretty GiB (one decimal) from MiB, integer-only math.
mib_to_gib_str() {
  local mib="$1"
  printf '%d.%d' $(( mib / 1024 )) $(( (mib % 1024) * 10 / 1024 ))
}

# ─── Resource sizing ────────────────────────────────────────────────────────
# Profiles size native parsing/rendering and workers, not local OCR models.
# Image text recognition uses the configured extract_text Vision binding.
recommend_profile() {
  local mem_mib="$1"
  if [ "$mem_mib" -lt 8192 ]; then printf 'micro\n'
  elif [ "$mem_mib" -lt 16384 ]; then printf 'small\n'
  elif [ "$mem_mib" -lt 32768 ]; then printf 'medium\n'
  else printf 'large\n'
  fi
}

# Populate REC_* globals for a profile + detected core count.
#   REC_PROFILE
#   REC_{DB,BACKEND,WORKER,CACHE,FRONTEND}_MEM   (MiB, e.g. 4096M written later)
#   REC_{DB,BACKEND,WORKER,CACHE,FRONTEND}_CPUS  (formatted X.XX)
#   REC_DATABASE_MAX_CONNECTIONS REC_EMBED_PARALLELISM REC_GRAPH_PARALLELISM
#   REC_PROVIDER_MAX_OUTBOUND REC_PROVIDER_QUERY_RESERVED
#   REC_REDIS_MAXMEMORY (MiB) REC_POSTGRES_SHM (MiB)
#   REC_STEADY_MIB REC_STARTUP_MIB REC_UPGRADE_MIB REC_REQUIRED_MIB REC_HEADROOM_MIB REC_FITS (0/1)
compute_plan() {
  local cpus="$1" mem_mib="$2" profile="$3"
  [ -n "$profile" ] || profile="$(recommend_profile "$mem_mib")"
  REC_PROFILE="$profile"

  # Larger hosts get a larger database tier, not more concurrent native jobs.
  local db_mem db_cc dbconn provider_max provider_reserve shm
  local be_mem=768 be_cc=200 wk_mem=1536 wk_cc=200
  local ca_mem=160 ca_cc=50 fe_mem=128 fe_cc=50
  case "$profile" in
    micro)
      db_mem=1024; db_cc=100; be_cc=100; wk_mem=1280; wk_cc=100
      dbconn=20; provider_max=8; provider_reserve=2; shm=256 ;;
    small)
      db_mem=2048; db_cc=200
      dbconn=25; provider_max=12; provider_reserve=3; shm=256 ;;
    medium)
      db_mem=4096; db_cc=300
      dbconn=30; provider_max=16; provider_reserve=4; shm=512 ;;
    large)
      db_mem=8192; db_cc=400
      dbconn=32; provider_max=24; provider_reserve=6; shm=1024 ;;
    *) err "unknown profile: $profile"; exit 1 ;;
  esac

  REC_DB_MEM=$db_mem; REC_BACKEND_MEM=$be_mem; REC_WORKER_MEM=$wk_mem
  REC_CACHE_MEM=$ca_mem; REC_FRONTEND_MEM=$fe_mem
  REC_DB_CPUS="$(clamp_cpu "$db_cc" "$cpus")"
  REC_BACKEND_CPUS="$(clamp_cpu "$be_cc" "$cpus")"
  REC_WORKER_CPUS="$(clamp_cpu "$wk_cc" "$cpus")"
  REC_CACHE_CPUS="$(clamp_cpu "$ca_cc" "$cpus")"
  REC_FRONTEND_CPUS="$(clamp_cpu "$fe_cc" "$cpus")"
  REC_DATABASE_MAX_CONNECTIONS=$dbconn
  REC_EMBED_PARALLELISM=8
  REC_GRAPH_PARALLELISM=16
  REC_PROVIDER_MAX_OUTBOUND=$provider_max
  REC_PROVIDER_QUERY_RESERVED=$provider_reserve
  REC_REDIS_MAXMEMORY=96
  REC_POSTGRES_SHM=$shm

  REC_STEADY_MIB=$(( db_mem + be_mem + wk_mem + ca_mem + fe_mem ))
  # The one-shot migrator shares the database tier and runs before the app.
  REC_STARTUP_MIB=$(( 2 * db_mem + ca_mem ))
  REC_UPGRADE_MIB=$(( REC_STEADY_MIB + db_mem ))
  REC_REQUIRED_MIB=$(( REC_STEADY_MIB > REC_STARTUP_MIB ? REC_STEADY_MIB : REC_STARTUP_MIB ))
  # Reserve max(512 MiB, 12% of RAM) for the kernel and host.
  local pct=$(( mem_mib * 12 / 100 ))
  REC_HEADROOM_MIB=$(( pct > 512 ? pct : 512 ))
  if [ "$REC_REQUIRED_MIB" -le $(( mem_mib - REC_HEADROOM_MIB )) ]; then
    REC_FITS=1
  else
    REC_FITS=0
  fi
}

# Clamp centi-cpu request to the detected core count; format as X.XX.
clamp_cpu() {
  local cc="$1" cpus="$2"
  # NB: compute max_cc on its own line — a single `local a=$2 b=$((a*…))` reads
  # the not-yet-assigned local and silently uses an outer/unset value.
  local max_cc=$(( cpus * 100 ))
  [ "$cc" -gt "$max_cc" ] && cc=$max_cc
  [ "$cc" -lt 25 ] && cc=25
  printf '%d.%02d' $(( cc / 100 )) $(( cc % 100 ))
}

print_plan_table() {
  printf '  %s%-10s %-9s %-6s%s\n' "$C_DIM" "role" "memory" "cpu" "$C_RESET"
  printf '  %s\n' "${C_DIM}─────────────────────────────────${C_RESET}"
  printf '  %-10s %-9s %-6s\n' "postgres" "${REC_DB_MEM}M"       "$REC_DB_CPUS"
  printf '  %-10s %-9s %-6s\n' "backend"  "${REC_BACKEND_MEM}M"  "$REC_BACKEND_CPUS"
  printf '  %-10s %-9s %-6s\n' "worker"   "${REC_WORKER_MEM}M"   "$REC_WORKER_CPUS"
  printf '  %-10s %-9s %-6s\n' "redis"    "${REC_CACHE_MEM}M"    "$REC_CACHE_CPUS"
  printf '  %-10s %-9s %-6s\n' "frontend" "${REC_FRONTEND_MEM}M" "$REC_FRONTEND_CPUS"
  printf '  %s\n' "${C_DIM}─────────────────────────────────${C_RESET}"
  printf '  limit sums: steady %s MiB, startup %s MiB (parallelism: embed %s, graph/doc %s, provider %s/%s, db budget %s)\n' \
    "$REC_STEADY_MIB" "$REC_STARTUP_MIB" "$REC_EMBED_PARALLELISM" \
    "$REC_GRAPH_PARALLELISM" "$REC_PROVIDER_MAX_OUTBOUND" \
    "$REC_PROVIDER_QUERY_RESERVED" "$REC_DATABASE_MAX_CONNECTIONS"
}

# A pin on any plan key protects the existing plan unless explicitly replaced.
write_resource_plan() {
  local file="$1" replace="$2" entry key
  local entries=(
    "IRONRAG_DB_CPUS=$REC_DB_CPUS"
    "IRONRAG_DB_MEMORY_LIMIT=${REC_DB_MEM}M"
    "IRONRAG_BACKEND_CPUS=$REC_BACKEND_CPUS"
    "IRONRAG_BACKEND_MEMORY_LIMIT=${REC_BACKEND_MEM}M"
    "IRONRAG_WORKER_CPUS=$REC_WORKER_CPUS"
    "IRONRAG_WORKER_MEMORY_LIMIT=${REC_WORKER_MEM}M"
    "IRONRAG_CACHE_CPUS=$REC_CACHE_CPUS"
    "IRONRAG_CACHE_MEMORY_LIMIT=${REC_CACHE_MEM}M"
    "IRONRAG_FRONTEND_CPUS=$REC_FRONTEND_CPUS"
    "IRONRAG_FRONTEND_MEMORY_LIMIT=${REC_FRONTEND_MEM}M"
    "IRONRAG_REDIS_MAXMEMORY=${REC_REDIS_MAXMEMORY}mb"
    "IRONRAG_POSTGRES_SHM_SIZE=${REC_POSTGRES_SHM}mb"
    "IRONRAG_DATABASE_MAX_CONNECTIONS=$REC_DATABASE_MAX_CONNECTIONS"
    "IRONRAG_INGESTION_EMBEDDING_PARALLELISM=$REC_EMBED_PARALLELISM"
    "IRONRAG_INGESTION_GRAPH_EXTRACT_PARALLELISM_PER_DOC=$REC_GRAPH_PARALLELISM"
    "IRONRAG_PROVIDER_CONCURRENCY_MAX_OUTBOUND=$REC_PROVIDER_MAX_OUTBOUND"
    "IRONRAG_PROVIDER_CONCURRENCY_QUERY_RESERVED=$REC_PROVIDER_QUERY_RESERVED"
  )
  if [ "$replace" != "1" ]; then
    for entry in "${entries[@]}"; do
      key="${entry%%=*}"
      if env_assignments find "$key" "$file"; then
        info "Resource plan pinned by ${key}; kept as-is (use --recompute-resources to refresh)."
        return 0
      fi
    done
  fi
  for entry in "${entries[@]}"; do
    env_file_set "${entry%%=*}" "${entry#*=}" "$file"
  done
  info "Selected resource profile: ${REC_PROFILE}."
}

local_origins() {
  printf 'http://127.0.0.1:%s,http://localhost:%s' "$1" "$1"
}

valid_port() {
  [[ "$1" =~ ^[1-9][0-9]{0,4}$ ]] && [ "$1" -le 65535 ]
}

write_network_settings() {
  local file="$1" port="$2" previous origin
  previous="$(env_literal IRONRAG_PORT "$file")"
  origin="$(env_literal IRONRAG_FRONTEND_ORIGIN "$file")"
  if [ "$port" != "$previous" ]; then
    env_file_set IRONRAG_PORT "$port" "$file"
  fi
  if [ -z "$origin" ] || { [ "$port" != "$previous" ] && [ "$origin" = "$(local_origins "${previous:-19000}")" ]; }; then
    env_file_set IRONRAG_FRONTEND_ORIGIN "$(local_origins "$port")" "$file"
  fi
}

compose_identity() {
  "${compose[@]}" config --format json 2>/dev/null | python3 -c '
import hashlib, json, re, sys
try:
    config = json.load(sys.stdin)
    project = config["name"]
    if not re.fullmatch(r"[a-z0-9][a-z0-9_-]*", project):
        raise ValueError("invalid project")
    names = []
    for key in ("postgres_data", "content_storage_data"):
        volume = config["volumes"][key]
        name = volume["name"]
        if volume.get("external") or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]*", name):
            raise ValueError("unverified volume")
        names.append(name)
    if sys.argv[1] == "1":
        for service, target, source in (
            ("postgres", "/var/lib/postgresql", "postgres_data"),
            ("startup", "/var/lib/ironrag/content-storage", "content_storage_data"),
            ("backend", "/var/lib/ironrag/content-storage", "content_storage_data"),
            ("worker", "/var/lib/ironrag/content-storage", "content_storage_data"),
        ):
            mounts = [v for v in config["services"][service].get("volumes", []) if v.get("target") == target]
            if len(mounts) != 1 or mounts[0].get("type") != "volume" or mounts[0].get("source") != source:
                raise ValueError("unverified data mount")
    digest = hashlib.sha256(json.dumps(config, sort_keys=True).encode()).hexdigest()
    print(project, *names, digest)
except (KeyError, TypeError, ValueError):
    sys.exit(1)
' "$IRONRAG_NEW_ENV_SECRETS"
}

compose_inputs_unambiguous() {
  local assignment_status=0
  env_assignments find COMPOSE_FILE "$env_file" || assignment_status=$?
  [ "$assignment_status" = 1 ] || return 1
  [ -z "${COMPOSE_FILE:-}" ] && [ ! -f "$INSTALL_DIR/docker-compose.override.yml" ] \
    && [ ! -f "$INSTALL_DIR/docker-compose.override.yaml" ] && [ ! -f "$INSTALL_DIR/compose.yaml" ] \
    && [ ! -f "$INSTALL_DIR/compose.yml" ] && [ ! -f "$INSTALL_DIR/compose.override.yaml" ] \
    && [ ! -f "$INSTALL_DIR/compose.override.yml" ]
}

live_env_unchanged() {
  [ ! -L "$live_env_file" ] || return 1
  if [ "$IRONRAG_NEW_ENV_SECRETS" = 1 ]; then
    [ ! -e "$live_env_file" ]
  else
    cmp -s "$IRONRAG_INSTALL_STAGE/original" "$live_env_file"
  fi
}

# Refuse a fresh password next to existing PGDATA. Only the two standard
# volume names for this project may be reset, never a custom cutover volume.
# A name match without matching Compose labels is not proof of ownership.
stale_data_volumes() {
  local compose_project="$1" logical expected matches vol by_name
  for logical in postgres_data content_storage_data; do
    expected="${compose_project}_${logical}"
    matches="$(docker volume ls --filter "label=com.docker.compose.project=${compose_project}" \
      --filter "label=com.docker.compose.volume=${logical}" --format '{{.Name}}')" || return 1
    while IFS= read -r vol; do
      if [ -n "$vol" ] && [ "$vol" != "$expected" ]; then
        err "This project has a nonstandard data volume. Restore its .env instead of resetting it."
        return 1
      fi
    done <<<"$matches"
    if [ -z "$matches" ]; then
      by_name="$(docker volume ls --filter "name=^${expected}$" --format '{{.Name}}')" || return 1
      if [ -n "$by_name" ]; then
        err "Cannot verify the Compose labels for ${by_name}. Restore the original .env instead of resetting it."
        return 1
      fi
    fi
    if [ "$matches" = "$expected" ]; then
      printf '%s\n' "$expected"
    fi
  done
}

# ─── Startup watcher ─────────────────────────────────────────────────────────
# Watch the one-shot startup container before bringing up app services. Some
# Compose versions block forever on `service_completed_successfully` dependents
# when startup restarts, so the installer owns the wait loop and reports the
# actual startup failure instead of leaving `ironrag-startup-1 Waiting`.
wait_for_startup_authority() {
  local wait_seconds="${IRONRAG_STARTUP_WAIT_SECS:-300}"
  local deadline=$(( $(date +%s) + wait_seconds ))
  local startup_id

  while [ "$(date +%s)" -lt "$deadline" ]; do
    startup_id="$("${compose[@]}" ps -a -q startup 2>/dev/null || true)"
    if [ -z "$startup_id" ]; then
      sleep 2
      continue
    fi

    local startup_logs
    startup_logs="$(docker logs "$startup_id" 2>&1 | tail -n 200)"

    local state status exit_code restart_count
    state="$(docker inspect "$startup_id" -f '{{.State.Status}}|{{.State.ExitCode}}|{{.RestartCount}}' 2>/dev/null || echo 'unknown|1|0')"
    status="${state%%|*}"
    state="${state#*|}"
    exit_code="${state%%|*}"
    restart_count="${state##*|}"

    if [ "$status" = "exited" ] && [ "$exit_code" = "0" ]; then
      return 0
    fi

    if { [ "$status" = "exited" ] && [ "$exit_code" != "0" ]; } \
      || { [ "$status" = "restarting" ] && [ "${restart_count:-0}" -gt 0 ]; }; then
      cat >&2 <<STARTUP_ERR
ERROR: ironrag-startup-1 failed before the API could start.

Last startup logs:
${startup_logs}

Stack is stopped now to avoid a silent restart loop.
STARTUP_ERR
      "${compose[@]}" stop startup backend worker frontend >/dev/null 2>&1 || true
      return 1
    fi

    sleep 3
  done

  startup_id="$("${compose[@]}" ps -a -q startup 2>/dev/null || true)"
  if [ -n "$startup_id" ]; then
    docker logs "$startup_id" --tail 200 >&2 || true
  fi
  err "ironrag-startup-1 did not finish within ${wait_seconds}s."
  "${compose[@]}" stop startup backend worker frontend >/dev/null 2>&1 || true
  return 1
}

# ─── Final summary ──────────────────────────────────────────────────────────
print_configuration_summary() {
  local env_file="$1"
  hr
  printf '%s\n' "${C_BOLD}Configuration${C_RESET}"
  if [ "${IRONRAG_NEW_ENV_SECRETS:-0}" = "1" ]; then
    ok "New .env created with random Postgres password, bootstrap token, and credential encryption key (not printed)."
  elif [ "${IRONRAG_IMAGE_PINS_UPDATED:-0}" = "1" ]; then
    ok "Existing .env preserved; official IronRAG images pinned to ${IRONRAG_TARGET_IMAGE_TAG}."
    info "Secrets, resource caps, and custom image overrides were left unchanged."
  else
    ok "Existing .env preserved; secrets and your tuned values unchanged."
  fi
  if env_value_nonempty IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN "$env_file"; then
    info "Admin bootstrap configured in .env."
  else
    info "Admin: create the first account in the UI on first visit."
  fi
  if env_value_nonempty "$PROVIDER_API_KEYS_JSON_B64_ENV" "$env_file"; then
    info "LLM providers: at least one API key set in .env."
  else
    info "LLM providers: none set — add a key in .env or via the UI later."
  fi
  hr
}

usage() {
  # Embedded (not self-read from "$0"): under `curl … | bash` the script has no
  # file path, so reading "$0" would print nothing.
  cat <<'USAGE'
IronRAG installer / updater — interactive setup wizard by default, fully
scriptable for CI / Ansible.

Usage: install.sh [VERSION] [INSTALL_DIR] [flags]
  VERSION       release tag to install, or "latest" (default: latest)
  INSTALL_DIR   target directory (default: ironrag)

Flags:
  -y, --yes, --non-interactive   Never prompt; use flags / env / existing .env / defaults.
      --interactive              Force the wizard even if no TTY is detected.
      --port <p>                 HTTP port (1–65535). Defaults to IRONRAG_PORT,
                                 then the saved port, then 19000.
      --profile <name>           micro|small|medium|large (native parsing + remote Vision)
                                 (default: auto-detected from host RAM).
      --admin-login <name>       Bootstrap admin login (default: create it in the UI).
      --admin-email <address>    Bootstrap admin email; the API requires the
                                 bootstrap login, email and password together.
      --plan-only                Detect + size + print the plan; write/deploy nothing.
      --recompute-resources      On a re-run, recompute resource caps from the host.
      --reset-volumes            Wipe stale data volumes when minting a fresh .env.
  -h, --help                     Show this help.

Environment variables (answer every prompt without a TTY):
  IRONRAG_PORT                   Published HTTP port.
  IRONRAG_PROFILE                Resource profile (micro|small|medium|large).
  IRONRAG_ADMIN_LOGIN            Bootstrap admin login.
  IRONRAG_ADMIN_EMAIL            Bootstrap admin email.
  IRONRAG_ADMIN_PASSWORD         Bootstrap admin password (secret; env only).
                                 Login, email and password are required together
                                 (all three or none): the API refuses to start
                                 with a partial bootstrap admin.
  IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64
                                 Normalized standard-base64 of a JSON object
                                 mapping exact provider kinds to API keys.
  IRONRAG_NONINTERACTIVE=1       Same as --non-interactive.
  IRONRAG_RESET_VOLUMES=1        Same as --reset-volumes.
  IRONRAG_RECOMPUTE_RESOURCES=1  Same as --recompute-resources.

Answer precedence:
  non-secret  flag > env > interactive prompt / existing .env > default
  secret      env  > existing .env > interactive prompt > skip

Secrets (admin password, provider API keys) are accepted via environment
variables or a pre-seeded .env only — never as flags, because argv is visible to
other processes (ps, /proc/<pid>/cmdline) and leaks into shell history and CI logs.

The wizard inspects the host (CPU + RAM), recommends a resource profile, and
prompts for port and the optional admin bootstrap (login, email and password
together). Provider keys come from the validated map
above or the UI. A re-run preserves existing .env secrets and tuned caps while
advancing official IronRAG image pins to the selected release tag.

Non-interactive example (no TTY, env-driven):
  IRONRAG_PORT=8080 IRONRAG_PROFILE=small \
  IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64="$(printf '%s' '{"provider-alpha":"secret-value"}' | base64 | tr -d '\n')" \
    ./install.sh --non-interactive
USAGE
}

# ─── Argument parsing ───────────────────────────────────────────────────────
parse_args() {
  VERSION_INPUT=""
  INSTALL_DIR_INPUT=""
  FORCE_NONINTERACTIVE=0
  FORCE_INTERACTIVE=0
  PLAN_ONLY=0
  RECOMPUTE_RESOURCES="${IRONRAG_RECOMPUTE_RESOURCES:-0}"
  # Flag tier for the non-secret answers (empty => fall through to env/prompt).
  FLAG_PORT=""
  FLAG_PROFILE=""
  FLAG_ADMIN_LOGIN=""
  FLAG_ADMIN_EMAIL=""
  local positional=()
  # need_value <flag-name> <next-arg-or-empty>: require a non-flag operand.
  need_value() {
    if [ "$#" -lt 2 ] || [ -z "$2" ] || [ "${2:0:1}" = "-" ]; then
      err "flag $1 requires a value"; usage; exit 2
    fi
  }
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -y|--yes|--non-interactive) FORCE_NONINTERACTIVE=1 ;;
      --interactive) FORCE_INTERACTIVE=1 ;;
      --plan-only) PLAN_ONLY=1 ;;
      --recompute-resources) RECOMPUTE_RESOURCES=1 ;;
      --reset-volumes) IRONRAG_RESET_VOLUMES=1 ;;
      --port) need_value "$1" "${2:-}"; FLAG_PORT="$2"; shift ;;
      --port=*) FLAG_PORT="${1#*=}"; need_value --port "$FLAG_PORT" ;;
      --profile) need_value "$1" "${2:-}"; FLAG_PROFILE="$2"; shift ;;
      --profile=*) FLAG_PROFILE="${1#*=}" ;;
      --admin-login) need_value "$1" "${2:-}"; FLAG_ADMIN_LOGIN="$2"; shift ;;
      --admin-login=*) FLAG_ADMIN_LOGIN="${1#*=}" ;;
      --admin-email) need_value "$1" "${2:-}"; FLAG_ADMIN_EMAIL="$2"; shift ;;
      --admin-email=*) FLAG_ADMIN_EMAIL="${1#*=}" ;;
      -h|--help) usage; exit 0 ;;
      --) shift; while [ "$#" -gt 0 ]; do positional+=("$1"); shift; done; break ;;
      -*) err "unknown flag: $1"; usage; exit 2 ;;
      *) positional+=("$1") ;;
    esac
    shift
  done
  VERSION_INPUT="${positional[0]:-${VERSION_INPUT:-latest}}"
  INSTALL_DIR_INPUT="${positional[1]:-${INSTALL_DIR_INPUT:-ironrag}}"
}

resolve_interactivity() {
  open_tty
  INTERACTIVE=1
  if [ "$FORCE_NONINTERACTIVE" = "1" ] || [ "${IRONRAG_NONINTERACTIVE:-0}" = "1" ]; then
    INTERACTIVE=0
  elif [ "$FORCE_INTERACTIVE" = "1" ]; then
    INTERACTIVE=1
  elif [ "$TTY_FD_OPEN" != "1" ]; then
    INTERACTIVE=0
  fi
}

# ─── Main ───────────────────────────────────────────────────────────────────
run_main() {
  install_env_cleanup_traps
  setup_colors
  parse_args "$@"
  resolve_interactivity

  local cpus mem_mib
  cpus="$(detect_cpus)"
  mem_mib="$(detect_mem_mib)"

  # Total wizard steps for the "step i/N" progress headers (interactive only):
  # 1 host+profile, 2 port, 3 admin, 4 summary.
  STEP_TOTAL=4
  STEP_NUM=0

  banner
  if [ "$INTERACTIVE" = "1" ]; then
    say "  Welcome. This wizard inspects your host and sets up IronRAG."
    say "  Press ${C_BOLD}Enter${C_RESET} to accept the ${C_DIM}[default]${C_RESET}; values are saved to .env."
  else
    info "Non-interactive mode (no prompts; using flags / env / existing .env / defaults)."
  fi
  say ""

  # ── Step 1: host detection + profile selection ──
  step "Host & resource profile"
  info "Host: ${C_BOLD}${cpus}${C_RESET} vCPU, ${C_BOLD}$(mib_to_gib_str "$mem_mib")${C_RESET} GiB RAM"

  local recommended profile pick=""
  recommended="$(recommend_profile "$mem_mib")"
  # flag > env > interactive prompt > recommended default.
  resolve_value pick "$FLAG_PROFILE" "${IRONRAG_PROFILE:-}" \
    "Resource profile (micro/small/medium/large)" "$recommended"
  case "$pick" in
    micro|small|medium|large) profile="$pick" ;;
    "") profile="$recommended" ;;
    *) warn "unrecognised profile '$pick'; using recommended '$recommended'"; profile="$recommended" ;;
  esac
  compute_plan "$cpus" "$mem_mib" "$profile"
  say ""
  info "Profile: ${C_BOLD}${REC_PROFILE}${C_RESET}${C_DIM}$( [ "$REC_PROFILE" = "$recommended" ] && printf ' (recommended)' )${C_RESET}"
  print_plan_table
  if [ "$REC_FITS" != "1" ]; then
    warn "Profile limits (up to ${REC_REQUIRED_MIB} MiB across steady state and startup) leave less than the"
    warn "reserved headroom on a $(mib_to_gib_str "$mem_mib") GiB host. On a swapless host this"
    warn "risks the kernel OOM killer — consider a smaller profile or more RAM."
    if [ "$INTERACTIVE" = "1" ]; then
      if ! ask_yes_no "Continue with this profile anyway?" "n"; then
        err "aborted by user"; exit 1
      fi
    fi
  fi
  say ""

  if [ -f "${INSTALL_DIR_INPUT}/.env" ]; then
    warn "Upgrade memory fit is unknown until you check the actual limits and replicas."
    info "The selected profile would overlap at ${REC_UPGRADE_MIB} MiB if its app containers stayed running."
    info "Pinned settings and existing containers can differ from that estimate."
    if [ "$REC_UPGRADE_MIB" -gt $(( mem_mib - REC_HEADROOM_MIB )) ]; then
      warn "Upgrade overlap (${REC_UPGRADE_MIB} MiB) exceeds the profile budget with host headroom."
      warn "Use a maintenance window to stop backend, worker and frontend before upgrading, or add memory."
    fi
  fi

  # ── Step 2: port ──
  step "Network port"
  local live_env_file="${INSTALL_DIR_INPUT}/.env" port="" saved_port=""
  if [ -L "$live_env_file" ] || { [ -e "$live_env_file" ] && [ ! -f "$live_env_file" ]; }; then
    err "Expected a regular .env file in the install directory."
    exit 2
  fi
  saved_port="$(env_literal IRONRAG_PORT "$live_env_file")"
  if [ -n "$saved_port" ] && ! valid_port "$saved_port" && [ -z "${FLAG_PORT}${IRONRAG_PORT:-}" ]; then
    err "Invalid IRONRAG_PORT in .env. Set --port to a decimal port between 1 and 65535."
    exit 2
  fi
  resolve_value port "$FLAG_PORT" "${IRONRAG_PORT:-}" \
    "Published HTTP port" "${saved_port:-$DEFAULT_PORT}"
  if ! valid_port "$port"; then
    err "Set --port or IRONRAG_PORT to a decimal port between 1 and 65535."
    exit 2
  fi
  IRONRAG_PORT="$port"

  # ── Step 3: admin bootstrap. The API accepts the bootstrap admin only as a
  #    complete login + email + password triple, so the wizard collects that
  #    triple: login and email via flag/env/prompt, password as a secret (env /
  #    prompt only). Non-interactive with no flag/env leaves the triple empty =>
  #    no admin write and the first account is created in the UI. ──
  local admin_login="" admin_email="" admin_pass=""
  declare -A NEW_PROVIDER=()
  if [ "$INTERACTIVE" = "1" ]; then
    say ""
    step "Admin bootstrap"
    info "${C_DIM}(optional — Enter to skip and create it in the UI)${C_RESET}"
  fi
  resolve_value admin_login "$FLAG_ADMIN_LOGIN" "${IRONRAG_ADMIN_LOGIN:-}" \
    "  Admin login" ""
  if [ -n "$admin_login" ]; then
    resolve_value admin_email "$FLAG_ADMIN_EMAIL" "${IRONRAG_ADMIN_EMAIL:-}" \
      "  Admin email" ""
    resolve_secret admin_pass "${IRONRAG_ADMIN_PASSWORD:-}" "  Admin password" ""
  elif [ -n "$FLAG_ADMIN_EMAIL" ] || [ -n "${IRONRAG_ADMIN_EMAIL:-}" ] \
    || [ -n "${IRONRAG_ADMIN_PASSWORD:-}" ]; then
    err "Set IRONRAG_ADMIN_LOGIN or --admin-login together with the admin email and password."
    exit 3
  fi
  if [ "$INTERACTIVE" = "1" ]; then
    info "${C_DIM}Provider credentials: pre-seed ${PROVIDER_API_KEYS_JSON_B64_ENV} or configure them in the UI.${C_RESET}"
  fi

  # ── Resolve version + download artifacts (skipped in plan-only) ──
  local VERSION RAW_BASE_URL INSTALL_DIR
  INSTALL_DIR="$INSTALL_DIR_INPUT"
  VERSION="$VERSION_INPUT"

  if [ "$PLAN_ONLY" = "1" ]; then
    say ""
    hr
    info "${C_BOLD}--plan-only${C_RESET}: nothing was written or deployed."
    info "Install dir: ${INSTALL_DIR}   Version: ${VERSION}   Port: ${IRONRAG_PORT}"
    hr
    return 0
  fi

  # Docker is only strictly required to deploy; the env-generation path can run
  # without it (and without network) for offline re-runs and tests.
  if [ "${IRONRAG_INSTALL_SKIP_DEPLOY:-0}" != "1" ]; then
    require_command docker
    docker compose version >/dev/null
  fi

  mkdir -p -- "$INSTALL_DIR"
  INSTALL_DIR="$(cd -- "$INSTALL_DIR" && pwd -P)"
  IRONRAG_INSTALL_STAGE="$(mktemp -d "${INSTALL_DIR}/.env.next.XXXXXX")"
  local artifacts="$INSTALL_DIR" env_file="$IRONRAG_INSTALL_STAGE/.env"
  if [ "${IRONRAG_INSTALL_SKIP_DOWNLOAD:-0}" = "1" ]; then
    # Offline / air-gapped re-run: reuse the artifacts already in INSTALL_DIR.
    [ "$VERSION" = "latest" ] && VERSION="local"
    if [ ! -f "${INSTALL_DIR}/docker-compose.yml" ] || [ ! -f "${INSTALL_DIR}/.env.example" ]; then
      err "IRONRAG_INSTALL_SKIP_DOWNLOAD=1 but ${INSTALL_DIR}/docker-compose.yml or .env.example is missing."
      exit 1
    fi
    info "Reusing existing ${INSTALL_DIR}/docker-compose.yml + .env.example (download skipped)."
  else
    if [ "$VERSION" = "latest" ]; then
      VERSION="$(resolve_release_tag)"
    fi
    RAW_BASE_URL="https://raw.githubusercontent.com/${REPOSITORY}/${VERSION}"
    say ""
    info "Installing IronRAG ${C_BOLD}${VERSION}${C_RESET} into ${C_BOLD}${INSTALL_DIR}${C_RESET}"
    artifacts="$IRONRAG_INSTALL_STAGE"
    download "${RAW_BASE_URL}/docker-compose.yml" "${artifacts}/docker-compose.yml"
    download "${RAW_BASE_URL}/.env.example" "${artifacts}/.env.example"
  fi

  local fresh_key
  IRONRAG_NEW_ENV_SECRETS=0
  if [ -f "$live_env_file" ]; then
    cp -- "$live_env_file" "$IRONRAG_INSTALL_STAGE/original"
    cp -- "$IRONRAG_INSTALL_STAGE/original" "$env_file"
  else
    cp -- "$artifacts/.env.example" "$env_file"
    IRONRAG_NEW_ENV_SECRETS=1
  fi
  chmod 600 "$env_file"
  validate_removed_provider_api_key_env_names "$env_file" || exit $?
  if [ "$IRONRAG_NEW_ENV_SECRETS" = 1 ]; then
    fresh_key="$(rand_hex_bytes 24)"
    env_file_set IRONRAG_POSTGRES_PASSWORD "$fresh_key" "$env_file"
    fresh_key="$(rand_hex_bytes 24)"
    env_file_set IRONRAG_BOOTSTRAP_TOKEN "$fresh_key" "$env_file"
  fi
  if [ "$IRONRAG_NEW_ENV_SECRETS" = 1 ] || ! env_value_nonempty IRONRAG_CREDENTIAL_MASTER_KEY "$env_file"; then
    fresh_key="$(rand_credential_master_key)"
    env_file_set IRONRAG_CREDENTIAL_MASTER_KEY "$fresh_key" "$env_file"
    if [ "$IRONRAG_NEW_ENV_SECRETS" = 0 ]; then
      warn "Adding a missing IRONRAG_CREDENTIAL_MASTER_KEY. A new key cannot decrypt existing credentials. Restore the original key if credentials were already stored."
    fi
  fi

  # Snapshot every secret/provider value BEFORE writing, to assert preservation.
  declare -A SECRET_BEFORE=()
  local k
  for k in "${PROVIDER_KEYS[@]}" "${SECRET_KEYS[@]}"; do
    SECRET_BEFORE["$k"]="$(env_get "$k" "$env_file")"
  done

  # Provider credentials have one generic, typed JSON-map path. An exported
  # value wins over the existing .env entry; an unset/blank value preserves the file.
  # Interactive provider setup belongs to the UI and does not require a
  # hardcoded provider catalog in this installer.
  local key existing env_val
  for key in "${PROVIDER_KEYS[@]}"; do
    existing="$(env_literal "$key" "$env_file")"
    env_val="${!key:-}"
    if [ -n "$env_val" ]; then
      env_val="$(normalize_provider_api_keys_b64 "$env_val")" || exit $?
      [ "$env_val" != "$existing" ] && NEW_PROVIDER["$key"]="$env_val"
    elif [ -n "$existing" ]; then
      normalize_provider_api_keys_b64 "$existing" >/dev/null || exit $?
    fi
  done

  write_network_settings "$env_file" "$IRONRAG_PORT"
  sync_release_image_pins "$env_file" "$VERSION"

  if [ -n "$admin_login" ]; then
    env_file_set "IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN" "$admin_login" "$env_file"
    [ -n "$admin_email" ] && env_file_set "IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL" "$admin_email" "$env_file"
    [ -n "$admin_pass" ] && env_file_set "IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD" "$admin_pass" "$env_file"
  fi
  require_admin_bootstrap_triple "$env_file" || exit $?

  # Provider keys the operator changed this run. Guard the empty-array
  # expansion: `"${!arr[@]}"` on an empty associative array aborts under
  # `set -u` on bash < 4.4 (RHEL/CentOS 7 ships 4.2), and on the unattended
  # path NEW_PROVIDER is always empty. `${#arr[@]}` is safe on every version.
  if [ "${#NEW_PROVIDER[@]}" -gt 0 ]; then
    for k in "${PROVIDER_KEYS[@]}"; do
      if [ -n "${NEW_PROVIDER[$k]:-}" ]; then
        env_file_set "$k" "${NEW_PROVIDER[$k]}" "$env_file"
      fi
    done
  fi

  write_resource_plan "$env_file" "$(( IRONRAG_NEW_ENV_SECRETS || RECOMPUTE_RESOURCES ))"

  # Only explicitly replaced credentials may differ.
  for k in "${PROVIDER_KEYS[@]}" "${SECRET_KEYS[@]}"; do
    local before="${SECRET_BEFORE[$k]}" after
    after="$(env_get "$k" "$env_file")"
    if [ -n "${NEW_PROVIDER[$k]:-}" ]; then continue; fi
    if [ -n "$admin_pass" ] && [ "$k" = "IRONRAG_UI_BOOTSTRAP_ADMIN_PASSWORD" ]; then continue; fi
    if [ "$before" != "$after" ]; then
      err "secret ${k} changed unexpectedly during staged .env write."
      exit 1
    fi
  done
  if [ "${IRONRAG_INSTALL_SKIP_DEPLOY:-0}" = "1" ] && [ "${IRONRAG_RESET_VOLUMES:-0}" = "1" ]; then
    warn "Skipping the volume reset: IRONRAG_INSTALL_SKIP_DEPLOY=1 never removes Docker volumes."
  fi
  local stale_volumes="" confirm_default=y compose_identity compose_project current_identity
  local compose=(docker compose --project-directory "$INSTALL_DIR" --env-file "$env_file" -f "$artifacts/docker-compose.yml")
  # COMPOSE_FILE in .env would select a different project for ordinary Compose
  # commands even though this installer explicitly selects a single file.
  local compose_file_status=0
  env_assignments find COMPOSE_FILE "$env_file" || compose_file_status=$?
  if [ "$compose_file_status" != 1 ] || [ -n "${COMPOSE_FILE:-}" ]; then
    err "Remove COMPOSE_FILE from .env and the environment and resolve the intended Compose project before installing."
    exit 1
  fi
  if [ "${IRONRAG_INSTALL_SKIP_DEPLOY:-0}" != 1 ]; then
    if ! compose_inputs_unambiguous; then
      err "Cannot install with additional Compose files. Restore the original .env and use one Compose file."
      exit 1
    fi
    require_command python3
    if ! compose_identity="$(compose_identity)"; then
      err "Invalid Compose configuration. Check docker-compose.yml and .env before deploying."
      exit 2
    fi
    compose_project="${compose_identity%% *}"
    if [ "$IRONRAG_NEW_ENV_SECRETS" = 1 ]; then
      if [ "$(printf '%s\n' "$compose_identity" | cut -d' ' -f2-3)" != "${compose_project}_postgres_data ${compose_project}_content_storage_data" ]; then
        err "Cannot reset or create .env with nonstandard data volumes. Restore the original .env."
        exit 1
      fi
      stale_volumes="$(stale_data_volumes "$compose_project")"
      if [ -n "$stale_volumes" ]; then
        if [ "${IRONRAG_RESET_VOLUMES:-0}" != 1 ]; then
          err ".env is missing but stale Docker volumes survive: ${stale_volumes//$'\n'/ }"
          err "Restore the original .env. Only use --reset-volumes to discard the data and start over."
          exit 1
        fi
        warn "Applying this configuration will permanently delete: ${stale_volumes//$'\n'/ }"
        confirm_default=n
      fi
    fi
  fi

  if [ "$INTERACTIVE" = 1 ]; then
    say ""
    step "Review"
    printf '  %-18s %s\n' "HTTP port" "$IRONRAG_PORT"
    if env_value_nonempty IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN "$env_file"; then
      printf '  %-18s %s\n' "Admin login" "$(env_literal IRONRAG_UI_BOOTSTRAP_ADMIN_LOGIN "$env_file")"
      printf '  %-18s %s\n' "Admin email" "$(env_literal IRONRAG_UI_BOOTSTRAP_ADMIN_EMAIL "$env_file")"
      printf '  %-18s %s\n' "Admin password" "$( [ -n "$admin_pass" ] && echo 'set' || echo 'unchanged' )"
    else
      printf '  %-18s %s\n' "Admin" "create in the UI on first visit"
    fi
    if [ "${#NEW_PROVIDER[@]}" -gt 0 ]; then
      printf '  %-18s %s\n' "Provider keys" "updated"
    elif env_value_nonempty "$PROVIDER_API_KEYS_JSON_B64_ENV" "$env_file"; then
      printf '  %-18s %s\n' "Provider keys" "unchanged"
    fi
    hr
    if ! ask_yes_no "Apply this configuration?" "$confirm_default"; then
      err "aborted by user"; exit 1
    fi
  fi

  if [ "${IRONRAG_INSTALL_SKIP_DEPLOY:-0}" != 1 ]; then
    info "Pulling images…"
    "${compose[@]}" pull
    current_identity="$(compose_identity)" || exit 1
    if [ "$current_identity" != "$compose_identity" ]; then
      err "Compose configuration changed during installation. Run the installer again."
      exit 1
    fi
    if [ "$IRONRAG_NEW_ENV_SECRETS" = 1 ]; then
      local current_volumes
      current_volumes="$(stale_data_volumes "$compose_project")"
      if [ "$current_volumes" != "$stale_volumes" ]; then
        err "Data volumes changed during installation. Check the project and run the installer again."
        exit 1
      fi
    fi
  fi
  if ! live_env_unchanged; then
    err ".env changed during installation. Review the current file and run the installer again."
    exit 1
  fi
  # A confirmed reset is irreversible. Run the replacement in a child that
  # ignores HUP/INT/TERM, so a group signal cannot kill docker or mv after the
  # volumes are gone; the parent records the signal and exits once it is done.
  local apply_interrupted=0 apply_rc=0
  trap 'apply_interrupted=1' HUP INT TERM
  local -a reset_volumes=()
  if [ -n "$stale_volumes" ]; then
    mapfile -t reset_volumes <<<"$stale_volumes"
  fi
  (
    trap '' HUP INT TERM
    if [ "$artifacts" = "$IRONRAG_INSTALL_STAGE" ]; then
      mv -f -- "$artifacts/docker-compose.yml" "$artifacts/.env.example" "$INSTALL_DIR/" || exit 10
    fi
    if [ "${IRONRAG_INSTALL_SKIP_DEPLOY:-0}" != 1 ]; then
      compose=(docker compose --project-directory "$INSTALL_DIR" --env-file "$env_file" -f "$INSTALL_DIR/docker-compose.yml")
      compose_inputs_unambiguous || exit 13
      current_identity="$(compose_identity)" || exit 13
      [ "$current_identity" = "$compose_identity" ] || exit 13
      if [ "$IRONRAG_NEW_ENV_SECRETS" = 1 ]; then
        current_volumes="$(stale_data_volumes "$compose_project")" || exit 13
        [ "$current_volumes" = "$stale_volumes" ] || exit 13
      fi
    fi
    live_env_unchanged || exit 13
    if [ -n "$stale_volumes" ]; then
      docker volume rm "${reset_volumes[@]}" >/dev/null || exit 11
    fi
    mv -f -- "$env_file" "$live_env_file" || exit 12
  ) || apply_rc=$?
  if [ "$apply_rc" -ne 0 ]; then
    if [ "$apply_rc" = 10 ]; then
      err "Could not install docker-compose.yml and .env.example; no volumes were changed."
    elif [ "$apply_rc" = 13 ]; then
      err "Compose inputs changed before apply; no volumes or .env were changed."
    elif [ -n "$stale_volumes" ]; then
      local kept_env="$IRONRAG_INSTALL_STAGE/.env"
      IRONRAG_INSTALL_STAGE=""
      err "The apply step failed (status ${apply_rc}) while the data volumes were scheduled for reset."
      err "The prepared file is kept at ${kept_env}; fix the error and re-run."
    else
      err "The apply step failed (status ${apply_rc}); no volumes were changed."
    fi
    exit "$apply_rc"
  fi
  cleanup_env_stage
  env_file="$live_env_file"
  compose=(docker compose --project-directory "$INSTALL_DIR" --env-file "$env_file" -f "$INSTALL_DIR/docker-compose.yml")
  install_env_cleanup_traps
  if [ "$apply_interrupted" = 1 ]; then
    if [ -n "$stale_volumes" ]; then
      err "Interrupted after the volume reset; ${live_env_file} is in place. Re-run to finish deployment."
    else
      err "Interrupted after writing ${live_env_file}. Re-run to finish deployment."
    fi
    exit 143
  fi

  # ── Deploy ──
  if [ "${IRONRAG_INSTALL_SKIP_DEPLOY:-0}" = "1" ]; then
    say ""
    ok "IRONRAG_INSTALL_SKIP_DEPLOY=1 — wrote ${env_file}, skipped docker compose."
    print_configuration_summary "$env_file"
    return 0
  fi

  say ""
  info "Starting PostgreSQL, Redis and the migrator…"
  "${compose[@]}" up -d postgres redis startup

  if ! wait_for_startup_authority; then
    exit 1
  fi

  info "Starting application services…"
  (
    "${compose[@]}" up -d backend worker frontend
    # Nginx resolves the backend upstream at startup. If Compose recreated the
    # backend container but left the frontend untouched, /v1 proxying can keep a
    # stale Docker DNS target until nginx restarts.
    "${compose[@]}" restart frontend >/dev/null
  )

  say ""
  hr
  ok "IronRAG ${VERSION} is starting."
  say "  Directory: ${INSTALL_DIR}"
  say "  App: ${C_BOLD}http://127.0.0.1:${IRONRAG_PORT}${C_RESET}"
  say "  MCP: http://127.0.0.1:${IRONRAG_PORT}/v1/mcp"
  hr
  print_configuration_summary "$env_file"
}

# Allow the test harness to source this file for unit-testing the pure
# functions without running the installer.
if [ "${IRONRAG_INSTALL_SOURCE_ONLY:-0}" = "1" ]; then
  return 0 2>/dev/null || true
fi

run_main "$@"
