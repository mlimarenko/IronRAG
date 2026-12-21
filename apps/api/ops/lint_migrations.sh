#!/usr/bin/env bash
# lint_migrations.sh — enforce IronRAG's frozen baseline + incremental migration set.
#
# `apps/api/migrations/0001_init.sql` is the frozen v1 baseline pinned by
# `apps/api/ops/baseline-checksum.txt`. Subsequent schema changes are added as
# flat, strictly sequential `NNNN_<slug>.sql` SQLx migrations (`0002`, `0003`,
# ...) applied automatically by the `startup` role.
#
# Exit codes: 0 = policy passes, 1 = policy violation, 2 = usage error.

set -euo pipefail

EXPECTED_MIGRATION="apps/api/migrations/0001_init.sql"
BASELINE_CHECKSUM_FILE="apps/api/ops/baseline-checksum.txt"
SELF_PATH="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"

usage() {
  cat >&2 <<EOF
Usage: lint_migrations.sh [--self-test] [--help]

Checks that $EXPECTED_MIGRATION exists with the recorded baseline checksum and
that any additional migrations are flat, strictly sequential NNNN_<slug>.sql
files starting at 0002.

Options:
  --self-test  Run isolated policy regression checks.
  --help       Print this help and exit 0.

Output: a JSON summary line on stdout.
EOF
  exit "${1:-0}"
}

SELF_TEST=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --self-test) SELF_TEST=1 ;;
    --help|-h) usage 0 ;;
    *) printf 'Unknown option: %s\n' "$1" >&2; exit 2 ;;
  esac
  shift
done

repo_root() {
  git rev-parse --show-toplevel 2>/dev/null || {
    printf 'Not inside a git repository.\n' >&2
    exit 2
  }
}

if [ "$SELF_TEST" -eq 1 ]; then
  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_CEILING_DIRECTORIES \
    GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_COMMON_DIR
  tempdir="$(mktemp -d)"
  trap 'rm -rf "$tempdir"' EXIT
  fake_repo="$tempdir/repo"
  mkdir -p "$fake_repo/apps/api/migrations" "$fake_repo/apps/api/ops"
  git -C "$fake_repo" init -q -b main
  printf '%s\n' 'select 1;' > "$fake_repo/$EXPECTED_MIGRATION"
  sha256sum "$fake_repo/$EXPECTED_MIGRATION" | cut -d' ' -f1 \
    > "$fake_repo/$BASELINE_CHECKSUM_FILE"

  pass_output="$(cd "$fake_repo" && bash "$SELF_PATH")" || {
    printf 'Self-test failed: primary baseline was rejected.\n' >&2
    exit 1
  }
  if ! printf '%s' "$pass_output" | grep -q '"valid":true'; then
    printf 'Self-test failed: primary baseline did not report valid JSON.\n' >&2
    exit 1
  fi

  printf '%s\n' 'select 2;' > "$fake_repo/apps/api/migrations/0002_additive_change.sql"
  inc_output="$(cd "$fake_repo" && bash "$SELF_PATH")" || {
    printf 'Self-test failed: valid incremental migration 0002 was rejected.\n' >&2
    exit 1
  }
  if ! printf '%s' "$inc_output" | grep -q '"valid":true'; then
    printf 'Self-test failed: valid incremental migration did not report valid JSON.\n' >&2
    exit 1
  fi

  printf '%s\n' 'select 4;' > "$fake_repo/apps/api/migrations/0004_skipped.sql"
  gap_output="$(cd "$fake_repo" && bash "$SELF_PATH")" && gap_exit=0 || gap_exit=$?
  if [ "$gap_exit" -eq 0 ] \
    || ! printf '%s' "$gap_output" | grep -q '"check":"migration_sequence"'; then
    printf 'Self-test failed: a gap in migration numbering was accepted.\n' >&2
    exit 1
  fi

  rm "$fake_repo/apps/api/migrations/0004_skipped.sql"
  printf '%s\n' 'select 2;' > "$fake_repo/apps/api/migrations/0002_duplicate.sql"
  dup_output="$(cd "$fake_repo" && bash "$SELF_PATH")" && dup_exit=0 || dup_exit=$?
  if [ "$dup_exit" -eq 0 ] \
    || ! printf '%s' "$dup_output" | grep -q '"check":"migration_sequence"'; then
    printf 'Self-test failed: duplicate migration version was accepted.\n' >&2
    exit 1
  fi

  rm "$fake_repo/apps/api/migrations/0002_duplicate.sql"
  printf '%s\n' 'select 3;' > "$fake_repo/apps/api/migrations/bad_name.sql"
  badname_output="$(cd "$fake_repo" && bash "$SELF_PATH")" && badname_exit=0 || badname_exit=$?
  if [ "$badname_exit" -eq 0 ] \
    || ! printf '%s' "$badname_output" | grep -q '"check":"migration_naming"'; then
    printf 'Self-test failed: malformed migration filename was accepted.\n' >&2
    exit 1
  fi

  rm "$fake_repo/apps/api/migrations/bad_name.sql"
  mkdir "$fake_repo/apps/api/migrations/nested"
  printf '%s\n' 'select 3;' > "$fake_repo/apps/api/migrations/nested/0003_nested.sql"
  nested_output="$(cd "$fake_repo" && bash "$SELF_PATH")" && nested_exit=0 || nested_exit=$?
  if [ "$nested_exit" -eq 0 ] \
    || ! printf '%s' "$nested_output" | grep -q '"check":"migration_layout"'; then
    printf 'Self-test failed: a nested migration was accepted.\n' >&2
    exit 1
  fi

  rm -r "$fake_repo/apps/api/migrations/nested"
  rm "$fake_repo/apps/api/migrations/0002_additive_change.sql"
  rm "$fake_repo/$EXPECTED_MIGRATION"
  missing_output="$(cd "$fake_repo" && bash "$SELF_PATH")" && missing_exit=0 || missing_exit=$?
  if [ "$missing_exit" -eq 0 ] \
    || ! printf '%s' "$missing_output" | grep -q '"check":"migration_sequence"'; then
    printf 'Self-test failed: missing primary baseline was not rejected.\n' >&2
    exit 1
  fi

  # An edited baseline must be rejected while the recorded checksum still names
  # the old content.
  printf '%s\n' 'select 1; -- drifted' > "$fake_repo/$EXPECTED_MIGRATION"
  drift_output="$(cd "$fake_repo" && bash "$SELF_PATH")" && drift_exit=0 || drift_exit=$?
  if [ "$drift_exit" -eq 0 ] \
    || ! printf '%s' "$drift_output" | grep -q '"check":"baseline_checksum"'; then
    printf 'Self-test failed: an edited baseline was accepted.\n' >&2
    exit 1
  fi

  sha256sum "$fake_repo/$EXPECTED_MIGRATION" | cut -d' ' -f1 \
    > "$fake_repo/$BASELINE_CHECKSUM_FILE"
  acknowledged_output="$(cd "$fake_repo" && bash "$SELF_PATH")" || {
    printf 'Self-test failed: an acknowledged baseline edit was rejected.\n' >&2
    exit 1
  }
  if ! printf '%s' "$acknowledged_output" | grep -q '"valid":true'; then
    printf 'Self-test failed: acknowledging the edit did not clear the finding.\n' >&2
    exit 1
  fi

  rm "$fake_repo/$BASELINE_CHECKSUM_FILE"
  unrecorded_output="$(cd "$fake_repo" && bash "$SELF_PATH")" && unrecorded_exit=0 || unrecorded_exit=$?
  if [ "$unrecorded_exit" -eq 0 ] \
    || ! printf '%s' "$unrecorded_output" | grep -q '"check":"baseline_checksum"'; then
    printf 'Self-test failed: a missing checksum record was accepted.\n' >&2
    exit 1
  fi

  printf 'Self-test passed: frozen baseline checksum and sequential incremental migrations are enforced.\n' >&2
  exit 0
fi

REPO_ROOT="$(repo_root)"
MIGRATIONS_DIR="$REPO_ROOT/apps/api/migrations"
EXPECTED_PATH="$REPO_ROOT/$EXPECTED_MIGRATION"
mapfile -t local_files < <(find "$MIGRATIONS_DIR" -type f -name '*.sql' -printf '%P\n' | sort)

findings=()
record_failure() {
  findings+=("{\"check\":\"$1\",\"file\":\"$2\",\"message\":\"$3\"}")
  printf '[FAIL] %s: %s\n' "$1" "$3" >&2
}

if [ ! -f "$EXPECTED_PATH" ]; then
  record_failure "migration_sequence" "0001_init.sql" "Required primary baseline is missing"
fi

expected_version=1
for migration in "${local_files[@]}"; do
  if [[ "$migration" == */* ]]; then
    record_failure "migration_layout" "$migration" "Nested migration subdirectories are not permitted"
    continue
  fi
  if ! [[ "$migration" =~ ^([0-9]{4})_[a-z0-9][a-z0-9_]*\.sql$ ]]; then
    record_failure "migration_naming" "$migration" "Migration filename must match NNNN_<snake_case>.sql"
    continue
  fi
  version=$((10#${BASH_REMATCH[1]}))
  if [ "$version" -eq 1 ] && [ "$migration" != "0001_init.sql" ]; then
    record_failure "migration_sequence" "$migration" "Version 0001 is reserved for 0001_init.sql"
    continue
  fi
  if [ "$version" -ne "$expected_version" ]; then
    record_failure "migration_sequence" "$migration" \
      "Expected sequential migration version $(printf '%04d' "$expected_version"), found $(printf '%04d' "$version")"
    continue
  fi
  expected_version=$((expected_version + 1))
done

CHECKSUM_PATH="$REPO_ROOT/$BASELINE_CHECKSUM_FILE"
if [ -f "$EXPECTED_PATH" ]; then
  actual_checksum="$(sha256sum "$EXPECTED_PATH" | cut -d' ' -f1)"
  if [ ! -f "$CHECKSUM_PATH" ]; then
    record_failure "baseline_checksum" "$BASELINE_CHECKSUM_FILE" \
      "Recorded baseline checksum is missing; write $actual_checksum into it"
  else
    recorded_checksum="$(tr -d '[:space:]' < "$CHECKSUM_PATH")"
    if [ "$actual_checksum" != "$recorded_checksum" ]; then
      record_failure "baseline_checksum" "0001_init.sql" \
        "Baseline changed ($recorded_checksum -> $actual_checksum). Do not edit 0001_init.sql in place; add a sequential 0002+ incremental migration instead (or update $BASELINE_CHECKSUM_FILE only for an approved guarded baseline transition)."
    fi
  fi
fi

printf '{"valid":%s,"findings":[' "$([ "${#findings[@]}" -eq 0 ] && printf true || printf false)"
(IFS=,; printf '%s' "${findings[*]}")
printf ']}\n'

[ "${#findings[@]}" -eq 0 ]
