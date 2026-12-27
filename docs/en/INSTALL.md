# Install and upgrade IronRAG

[Capacity planning](./CAPACITY-PLANNING.md) · [Models](./AI-BINDINGS.md) · [Русский](../ru/INSTALL.md)

For a new server, use the [installer](#new-installation) or
[Helm](#kubernetes). If you already have a database, check the
[upgrade instructions](#upgrades) first. **Do not attach a PostgreSQL 18
data volume to PostgreSQL 19.**

## New installation

To deploy, you need Bash, `curl` or `wget`, Docker with `docker compose` and
access to the images. The installer uses Python 3 to validate the Compose
configuration. For one worker and filesystem storage, start with 4 vCPU and
6 GiB RAM. On this host the installer suggests `micro` for trials. Choose
`small` for the standard Compose memory limits.

1. In a new installation directory, download the script and check the plan:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/mlimarenko/IronRAG/master/install.sh -o install.sh
   bash install.sh --profile small --non-interactive --plan-only
   ```

   `--plan-only` does not pull images, write `.env` or check an existing
   database for compatibility. [Compare profiles and peaks](./CAPACITY-PLANNING.md#installer-profiles).

2. The installer defaults to `./ironrag`. It compares the latest GitHub
   release with the stable tags it finds and picks the highest version.
   The tag can be newer than the release. To pin a release, pass its tag
   and the directory first: `bash install.sh "$VERSION" "$INSTALL_DIR"`.

   ```sh
   bash install.sh --profile small
   cd ironrag
   docker compose ps -a
   ```

3. Check that `startup` exited with code `0` and `backend`, `worker` and
   `frontend` are `healthy`. If startup fails, check
   `docker compose logs --tail=80 startup`. Keep the volumes intact.
4. Open [http://127.0.0.1:19000](http://127.0.0.1:19000) or the port you chose.
   Sign in as administrator or create the first administrator if you skipped
   that step. Restrict access before first sign-in: Compose publishes the port
   on the host.
5. [Assign models to library tasks](./AI-BINDINGS.md).
   Images and scans need a Vision-capable `extract_text` binding. Upload a
   document and [check the processing result](./PIPELINE.md).

Keep a backup of `.env` in protected storage. If `IRONRAG_CREDENTIAL_MASTER_KEY`
is missing or empty, the installer generates a new key even in an existing
`.env`. It cannot decrypt old credentials. **Restore the original `.env`
and key before rerunning the installer.**

`--reset-volumes` deletes data. The installer requires a matching volume name
and both Compose labels (project and volume). Without them it refuses the reset.

## Unattended installation

Use `--non-interactive` to suppress prompts. A piped script can still open
`/dev/tty`. Port and profile flags take precedence over `IRONRAG_PORT` and
`IRONRAG_PROFILE`.

```sh
bash install.sh --non-interactive --profile small --port 8080
```

For an initial administrator, supply `IRONRAG_ADMIN_LOGIN`, `IRONRAG_ADMIN_EMAIL`
and `IRONRAG_ADMIN_PASSWORD` together through the environment or leave all
three unset. Pass secrets from protected storage, not as command arguments.
Run `bash install.sh --help` for all options.

### Provider API keys

Add credentials in the UI or set `IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64` to a
standard Base64-encoded JSON object. Map each exact provider `kind` to its
API key string. Base64 is not encryption. The installer uses Python 3 to
validate a nonempty map.

The map accepts at most 256 entries and 1 MiB of JSON before encoding,
128 UTF-8 bytes per name and 64 KiB per value. A nonempty environment variable
replaces the whole map; a blank value preserves the one in `.env`. Replace
old `IRONRAG_<PROVIDER>_API_KEY` variables with the map. Write one assignment
per line in `.env`; a quoted value may span several lines.

### Sign-in, proxy and diagnostics

- [OIDC and roles](./IAM.md). Set the public origin in `IRONRAG_FRONTEND_ORIGIN`.
  New SSO users default to `viewer`. `IRONRAG_OIDC_ADMIN_ON_FIRST_LOGIN=true`
  grants `admin` to **every** newly admitted SSO user, not just one account.
- [Reverse proxy, TLS and branding](./FRONTEND-TRANSPORT.md).
- [Logs and telemetry](./OBSERVABILITY.md). The browser collector endpoint
  `VITE_OTEL_EXPORTER_OTLP_ENDPOINT` is a build setting. Export needs user
  consent. The web container proxies `/otlp/` to `IRONRAG_OTLP_UPSTREAM`.
  To report internal API errors to GlitchTip or Sentry, use an HTTPS DSN
  file via `IRONRAG_ERROR_REPORTING_DSN_FILE`.
- [Encryption key storage and rotation](./CREDENTIAL-ENCRYPTION.md).

## From source

For a **new** local project with separate volumes, use the checked-out files
to prepare `.env`, then build and start the images:

```sh
git clone https://github.com/mlimarenko/IronRAG.git
cd IronRAG
IRONRAG_INSTALL_SKIP_DOWNLOAD=1 IRONRAG_INSTALL_SKIP_DEPLOY=1 \
  bash install.sh local . --profile small --non-interactive
make docker-local-build
make docker-local-up
docker compose ps -a
```

`make` derives the version from Git. A plain `docker compose up` alone does
not select the locally built images.

## Kubernetes

Prepare [chart values](../../charts/ironrag/values.yaml) for your domain,
storage and image versions. Check `app.frontendOrigin` and the `api`, `worker`
and `web` images. Without a `digest` or `tag`, the chart uses `v<appVersion>`
from [Chart.yaml](../../charts/ironrag/Chart.yaml).

1. Create the [application Secret](../../charts/ironrag/templates/runtime-secret.yaml),
   including `IRONRAG_CREDENTIAL_MASTER_KEY`. Set `runtimeSecret.existingSecret`
   and `runtimeSecret.restartNonce`. Change `restartNonce` whenever you update
   the Secret. Leave `app.providerSecrets` and `app.credentialMasterKey` empty.
   OIDC requires an external Secret.
2. For bundled PostgreSQL and S4, configure the
   [dependency Secret](../../charts/ironrag/templates/bundled-dependency-secret.yaml)
   through `bundledDependencySecret.existingSecret` and
   `bundledDependencySecret.restartNonce`. Check that the application's
   connection settings match the dependencies.
3. Set `RELEASE`, `NAMESPACE` and the path `VALUES` to your file. From the
   repository root, run:

   ```sh
   helm lint ./charts/ironrag -f "$VALUES"
   helm upgrade --install "$RELEASE" ./charts/ironrag \
     --namespace "$NAMESPACE" --create-namespace -f "$VALUES" \
     --wait --wait-for-jobs --timeout 20m
   ```

Check `startup` completion and API, worker and web readiness. For autoscaling,
recalculate the [connection budget](./CAPACITY-PLANNING.md#connections-and-concurrency).

## Upgrades

Check the installed version against the [release notes](../../CHANGELOG.md)
and [schema transitions](./CLI.md#schema-rollout). Upgrade PostgreSQL major
versions separately from application schema changes. Keep the project name,
volumes, sources, keys and configuration.

Before upgrading, verify that you can restore the database and files to the
same point in time with the saved keys. Create, transfer and verify backups
without interrupting service or blocking writes. If you cannot do this online,
postpone the upgrade. On failure, stop the backup, not the service.

For a compatible upgrade, use the existing installation directory and an
explicit release tag. Check the port, public origin, `docker-compose.yml` and
`.env`. The installer downloads the release configuration and updates official
application image tags. It leaves third-party images and `@sha256:` pins
unchanged. Check those versions separately.

The installer reuses the port from `.env` unless you pass `--port` or set
`IRONRAG_PORT` in the environment. A port change updates `IRONRAG_FRONTEND_ORIGIN`
only for the default `127.0.0.1` and `localhost` pair on the previous port.
Custom origins stay unchanged.

Canceling at the confirmation prompt or failing configuration validation leaves
`.env` and volumes untouched. `IRONRAG_INSTALL_SKIP_DEPLOY=1` only prepares
files. It skips Docker Compose and image pulls and leaves volumes alone even
with `--reset-volumes`. The installer rejects `COMPOSE_FILE` in `.env` or the
environment even in this mode. Do not use it to recover a lost `.env`.

During a confirmed reset the installer defers `HUP`, `INT` and `TERM` until
it writes the new `.env`. If volume removal or file replacement fails, the
installer reports the path to the prepared `.env`. Check which volumes
remain before retrying. Volume removal cannot be rolled back, and the
installer cannot defer `SIGKILL`.

`--profile` alone does not replace pinned settings. `--recompute-resources`
replaces the **entire** plan. If the old containers keep running,
[allow room for the migrator](./CAPACITY-PLANNING.md). Check `startup` and
service health again after the upgrade.

### Upgrade bundled PostgreSQL to 19

New installations use PostgreSQL 19 and pgvector 1.0.0. Replacing the image
does not upgrade the extension in an existing database. After installing
the new image, review the [pgvector upgrade notes](https://github.com/pgvector/pgvector#10)
and run `ALTER EXTENSION vector UPDATE;` as the extension owner in each
IronRAG database. Check `SELECT extversion FROM pg_extension WHERE extname = 'vector';`.

PostgreSQL 18 needs
a logical migration to a new volume. For external PostgreSQL, follow the
provider's major upgrade procedure and check pgvector compatibility.

Before migrating, run `SHOW wal_level;` on the **PostgreSQL 18 source**.
It must return `logical`. The default is `replica`, and
[`wal_level` only takes effect at server startup](https://www.postgresql.org/docs/18/runtime-config-wal.html#GUC-WAL-LEVEL).
Check replication privileges, available slots and WAL senders on the
[source](https://www.postgresql.org/docs/18/logical-replication-config.html)
and available replication workers on the
[target](https://www.postgresql.org/docs/19/logical-replication-config.html).
If replication is not ready, do not start the dump. Schedule server
configuration separately. Never restart the database for a backup.

1. Test the migration on a copy in a separate PostgreSQL 19 cluster. Compare
   encoding, locale, extensions, roles, grants, the migration ledger, indexes
   and representative data. Measure the maintenance window.
2. Prepare a separate PostgreSQL 19 cluster on a **new volume** without
   switching the app. Keep the old volume, image, content storage and keys.
   If you export roles separately, protect the dump: it may contain password hashes.
3. Before taking the snapshot, check that the publication covers every table
   that can change and that tables with updates or deletes have a usable
   `REPLICA IDENTITY`. [Logical replication does not copy DDL](https://www.postgresql.org/docs/19/logical-replication-restrictions.html).
   Defer migrations and indexing with new embedding dimensions until after
   cutover. IronRAG creates vector tables on first use. Check queued jobs too.
   Keep ordinary writes running. If the schema changes, keep the source as
   primary and restart the migration from a new snapshot.
4. Create a logical `pgoutput` slot on the source and export its snapshot.
   Pass the snapshot name to `pg_dump --snapshot` and create a custom-format
   dump. Keep the connection that created the slot open and idle until the
   dump finishes. Restore the dump with
   `pg_restore --exit-on-error --no-publications --no-subscriptions`.
   Point the subscription at the same slot (`create_slot=false`, `copy_data=false`)
   to apply changes since the snapshot without copying rows twice.
5. Only at cutover, stop writes from the API, workers, connectors and scheduled
   jobs. Drain transactions and confirm that the target applied the final write.
   Copy each sequence's `last_value` and `is_called` from PostgreSQL 18. Compare schema,
   data, sequences, server and pgvector versions, migration ledger, grants and
   vector search. Do not switch if checks fail. Disable the subscription before
   writing to the new database.
6. Attach the verified volume. In Compose, set `IRONRAG_POSTGRES_VOLUME_NAME`
   and start the database with `docker compose up -d --no-deps postgres`. In
   Helm, select the PVC in `dependencies.postgres.persistence.existingClaim`.
   Never run two PostgreSQL instances on the same volume. Start the app and
   check readiness before reopening traffic.

Monitor disk space for WAL: the slot retains it on the source. When the
migration finishes or you cancel it, drop the temporary subscription and
confirm that its slot is gone. After the first write to the new database,
switching back to the old volume would lose new data.

### Upgrade from v0.6.3 to v0.6.4

Schedule downtime. Check the source schema against the
[`text-publication-schema` requirements](./CLI.md#migrate-text-publication-schema).
Use the release configuration and one verified backend image for migration,
`startup`, API and worker. Retain the PostgreSQL, pgvector and Redis versions
and the original content store.

Keep the v0.6.3 keys, configuration and images. After verifying the backup,
start the maintenance window: block new requests, drain work and stop all
writers, including external connectors and maintenance jobs. Prevent automatic
restarts. Confirm writes have stopped. Keep the database and content store
available for the migration.

#### Compose

Set `IRONRAG_BACKEND_IMAGE` and `IRONRAG_FRONTEND_IMAGE` in the existing `.env`
to the verified v0.6.4 images. To stop the app and run the read-only check:

```sh
docker compose config --quiet
docker compose pull startup backend worker frontend
docker compose stop frontend backend worker startup
docker compose run --rm --no-deps --entrypoint /usr/local/bin/ironrag-maintenance \
  backend migrate text-publication-schema --json
```

If the check succeeds, apply the migration with the same image and environment.

```sh
docker compose run --rm --no-deps --entrypoint /usr/local/bin/ironrag-maintenance \
  backend migrate text-publication-schema --apply --json
```

After a successful apply, recreate `startup`:

```sh
docker compose up -d --no-deps --no-build --force-recreate startup
docker compose ps -a startup
```

Wait for exit code `0`, then run
`docker compose up -d --no-deps --no-build backend worker frontend`.

#### Helm

1. Pause GitOps reconciliation and HPA. Scale old API and worker deployments
   to zero and verify all writers have stopped. Use the same backend digest
   for `api.image.digest` and `worker.image.digest`. Set `web.image.digest`
   to the frontend digest. Digests take precedence over tags.
2. With `startup.mode=startup_job`, prepare a separate Job template:

   ```sh
   helm template "$RELEASE" ./charts/ironrag --namespace "$NAMESPACE" \
     -f "$VALUES" --show-only templates/startup-job.yaml > maintenance-preview.yaml
   ```

3. Give the Job a name outside `*-startup-r<revision>` and remove Helm and
   Argo hook annotations. Set `spec.backoffLimit: 0` and `restartPolicy: Never`.
   Preserve the environment, volumes, security context, dependency checks,
   registry access and network policy labels. Check the ConfigMap, Secret,
   database and service account permissions. Replace the `startup` command:

   ```yaml
   command: ["/usr/local/bin/ironrag-maintenance"]
   args: ["migrate", "text-publication-schema", "--json"]
   ```

4. Run the Job in the original namespace. After a successful report, create a
   second Job with a different name and `--apply` in `args`. Only after it
   succeeds, upgrade the release with normal replica counts and
   `--wait --wait-for-jobs`. Do not automatically roll back to the old app.

For both methods, wait for service readiness and update the connectors to
the same release before resuming traffic. On failure keep writes stopped.
Do not edit the SQLx ledger. After applying the schema, returning to v0.6.3
requires the coordinated backup and matching images.

### Upgrade from v0.6.2 to v0.6.3

These public releases share a schema checksum. Keep `.env`, volumes and keys.
Set the `v0.6.3` tag on `IRONRAG_BACKEND_IMAGE` and `IRONRAG_FRONTEND_IMAGE`
and run:

```sh
docker compose pull startup backend worker frontend
docker compose up -d startup backend worker frontend
docker compose ps -a
```

Check `startup` exit status and service health. With Helm, update API,
worker and web images together. Update connectors without upgrading the database
or storage. External clients requesting full graphs must use the
[graph preparation flow](../../CHANGELOG.md#063).
