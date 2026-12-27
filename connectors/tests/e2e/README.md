# Local Docker E2E

The opt-in suites use a real pinned YouTrack Server. The full-stack suite also
uses images from a tagged IronRAG release, its PostgreSQL/Redis/worker services,
the built connector image, and a deterministic local OpenAI-compatible
provider. No external model or production service is called.

The lifecycle crosses three YouTrack REST pages and verifies create, no-op,
rename/body update, empty-body replacement, creation, deletion, connector
restart with the same SQLite volume, IronRAG source revisions, worker-produced
knowledge chunks, search, soft deletion, and final reaping.

All published ports bind to loopback. The commands below use unique Compose
project names and cleanup only those projects. Do not replace the scoped
`docker compose down` commands with a global Docker prune.

## Prerequisites

- Docker with Compose v2.
- Python 3.15 and `uv`.
- Node.js and the web project's Playwright for the one-time YouTrack wizard.
- A clean checkout of the IronRAG release under test for its Compose file.

From `connectors/`, install the browser selected by the web lockfile:

```bash
export E2E_RUN="$(date +%s)-$$"
export IRONRAG_CONNECTOR_E2E_TMP="$(mktemp -d "${TMPDIR:-/tmp}/ironrag-youtrack-e2e-$E2E_RUN.XXXXXXXX")"
export PLAYWRIGHT_BROWSERS_PATH="$IRONRAG_CONNECTOR_E2E_TMP/playwright"
export PLAYWRIGHT_SKIP_BROWSER_GC=1
uv sync --locked --extra dev
npm ci --prefix ../apps/web
../apps/web/node_modules/.bin/playwright install --only-shell chromium
```

Keep both Playwright variables exported for the bootstrap and test commands.
The browser is isolated from the shared Playwright cache.

## 1. Start IronRAG and YouTrack

From `connectors/`, select the release checkout. The exact tag pins both images:

```bash
export IRONRAG_SOURCE=/absolute/path/to/IronRAG
export IRONRAG_E2E_VERSION="$(git -C "$IRONRAG_SOURCE" describe --tags --exact-match --match 'v[0-9]*')"
export IRONRAG_PROJECT="ironrag-youtrack-full-e2e-$E2E_RUN"
export YOUTRACK_PROJECT="ironrag-youtrack-e2e-$E2E_RUN"
export CONNECTOR_PROJECT="ironrag-youtrack-connector-e2e-$E2E_RUN"
export IRONRAG_E2E_NETWORK="${IRONRAG_PROJECT}_default"
export YOUTRACK_E2E_NETWORK="${YOUTRACK_PROJECT}_default"
export YOUTRACK_E2E_CONTAINER="${YOUTRACK_PROJECT}-youtrack-1"
export CONNECTOR_E2E_CONTAINER="${CONNECTOR_PROJECT}-connector-1"
export IRONRAG_BOOTSTRAP_ENV="$IRONRAG_CONNECTOR_E2E_TMP/ironrag.env"
export YOUTRACK_E2E_ENV_FILE="$IRONRAG_CONNECTOR_E2E_TMP/youtrack.env"

IRONRAG_E2E_ENV_FILE="$IRONRAG_BOOTSTRAP_ENV" \
  node tests/e2e/bootstrap_ironrag.cjs

docker compose -p "$IRONRAG_PROJECT" \
  --env-file "$IRONRAG_BOOTSTRAP_ENV" \
  -f "$IRONRAG_SOURCE/docker-compose.yml" \
  up -d --pull missing --no-build --wait --wait-timeout 300 \
  postgres redis startup backend worker frontend

docker compose -p "$YOUTRACK_PROJECT" \
  -f tests/e2e/docker-compose.yml \
  up -d --pull missing --wait --wait-timeout 300

YOUTRACK_E2E_ENV_FILE="$YOUTRACK_E2E_ENV_FILE" \
  node tests/e2e/bootstrap_youtrack.cjs
```

Both bootstrap files are created atomically with mode `0600`. The scripts do
not print the generated passwords or API tokens. The YouTrack bootstrap
completes the free-license wizard; run it only after accepting the JetBrains
License Agreement and Privacy Policy for the local test installation.

## 2. Provision the mock provider and scoped IronRAG runtime

Start only the provider first. The external network names are deliberately
tied to the two isolated projects above:

```bash
export FULL_STACK_COMPOSE=tests/e2e/docker-compose.full.yml
export CONNECTOR_E2E_ENV_FILE=$IRONRAG_CONNECTOR_E2E_TMP/connector.env
export CONNECTOR_E2E_ROUTING_FILE=$IRONRAG_CONNECTOR_E2E_TMP/routing.yaml
export CONNECTOR_E2E_HOST_ENV_FILE=$IRONRAG_CONNECTOR_E2E_TMP/host.env

docker compose -p "$CONNECTOR_PROJECT" \
  -f "$FULL_STACK_COMPOSE" \
  up -d --build --wait mock-provider

set -a
source "$IRONRAG_BOOTSTRAP_ENV"
set +a
export IRONRAG_E2E_MOCK_PROVIDER_URL=http://mock-provider:8080/v1
export IRONRAG_E2E_RUNTIME_FILE=$IRONRAG_CONNECTOR_E2E_TMP/runtime.json
uv run --locked python tests/e2e/bootstrap_full_stack.py

set -a
source "$YOUTRACK_E2E_ENV_FILE"
set +a
uv run --locked python tests/e2e/prepare_connector_runtime.py
```

`bootstrap_full_stack.py` creates an isolated library, configures its five ingestion and query
Ollama-profile bindings against the deterministic provider, and mints a
library-scoped token with only `library_read` and `library_write` permissions.
Its six-key runtime artifact carries the service URL and token, the workspace
and library slugs used for the friendly routing reference, and the internal
workspace and library IDs retained for IAM and lifecycle assertions.
`prepare_connector_runtime.py` converts that runtime into connector, routing,
and host-test files without exposing secrets. The generated routing target is
`<workspace-slug>/<library-slug>`; no UUID appears in routing configuration.
The two secret-bearing environment files use mode `0600`; the non-secret
routing file uses mode `0644` so container UID 10001 can read the bind mount.

## 3. Build and test the connector container

Start the connector built from this tree on both isolated Docker networks:

```bash
set -a
source "$CONNECTOR_E2E_HOST_ENV_FILE"
set +a
docker compose -p "$CONNECTOR_PROJECT" \
  --env-file "$CONNECTOR_E2E_HOST_ENV_FILE" \
  -f "$FULL_STACK_COMPOSE" \
  up -d --build --wait connector

set -a
source "$YOUTRACK_E2E_ENV_FILE"
source "$CONNECTOR_E2E_HOST_ENV_FILE"
set +a
uv run --locked --extra dev pytest -vv -m live tests/e2e
```

The full-stack test removes its synthetic articles from both YouTrack and the
active IronRAG catalog before returning. The Docker volumes remain available
for inspection until the explicit cleanup below.

## Real YouTrack only

To run the faster adapter lifecycle with an in-memory IronRAG double:

```bash
set -a
source "$YOUTRACK_E2E_ENV_FILE"
set +a
uv run --locked --extra dev pytest -vv -m live tests/e2e/test_youtrack_live_lifecycle.py
```

Destructive YouTrack tests default to loopback. A deliberately isolated remote
fixture additionally requires `YOUTRACK_E2E_ALLOW_REMOTE_DESTRUCTIVE=1`.

## Cleanup

```bash
docker compose -p "$CONNECTOR_PROJECT" \
  --env-file "$CONNECTOR_E2E_HOST_ENV_FILE" \
  -f "$FULL_STACK_COMPOSE" \
  down -v --remove-orphans --timeout 120

docker compose -p "$YOUTRACK_PROJECT" \
  -f tests/e2e/docker-compose.yml \
  down -v --remove-orphans --timeout 120

docker compose -p "$IRONRAG_PROJECT" \
  --env-file "$IRONRAG_BOOTSTRAP_ENV" \
  -f "$IRONRAG_SOURCE/docker-compose.yml" \
  down -v --remove-orphans --timeout 120


rm -f "$IRONRAG_BOOTSTRAP_ENV" "$YOUTRACK_E2E_ENV_FILE" \
  "$IRONRAG_E2E_RUNTIME_FILE" "$CONNECTOR_E2E_ENV_FILE" \
  "$CONNECTOR_E2E_ROUTING_FILE" "$CONNECTOR_E2E_HOST_ENV_FILE"
```
