# PostgreSQL image

The database image extends a pinned pgvector image with PostgreSQL 19.0 and
vector 0.8.7. The Dockerfile lists the Debian security pins once. The build
upgrades only installed packages, checks every installed version against its
pin, and rejects changes outside that list and the explicit purge list.

The base image installs GnuPG only to verify apt repositories during the build.
Neither the entrypoint nor the chart invokes `gpg`, and the container runs with a
read-only root filesystem. The build purges `gnupg`, `gpg`, `gpg-wks-client`,
`gpg-wks-server` and `libsqlite3-0`; this removes CVE-2025-7458 without touching
PostgreSQL or vector. `gpgv` stays installed because apt uses it for repository
signatures.

`zlib1g` is reported through the zlib source package, but Debian does not build
`contrib/minizip` in bookworm and no minizip binary is installed. `libxml2` is
linked by PostgreSQL itself and has no fixed bookworm package; the image keeps
the bookworm library and the finding remains a publisher limitation.

The image runs as UID 999, so it removes the base image's unused
`/usr/local/bin/gosu`. PostgreSQL, libpq and vector runtime files keep their
original hashes.

`image:postgres:build` publishes the database image separately from the
application images. The chart defaults to public pgvector. To use the project
image, set `dependencies.postgres.image.repository` and
`dependencies.postgres.image.digest`. Use `imagePullSecrets` for a private registry.

For a native local build from the repository root:

```sh
docker build --file charts/ironrag/postgres/Dockerfile --target postgres \
  --build-arg CI_COMMIT_SHA="$(git rev-parse HEAD)" \
  --tag ironrag-postgres:local charts/ironrag/postgres
```

The Dockerfile sets `USER 999:999` and keeps the base entrypoint and
`PGDATA=/var/lib/postgresql/19/docker`. Mount the volume at `/var/lib/postgresql`.
Before initializing an empty data directory, the entrypoint checks for older
clusters in standard locations, including `/var/lib/postgresql/18/docker`.
It does not find arbitrary custom directories or upgrade a cluster. Follow the
[major-version upgrade instructions](../../../docs/en/INSTALL.md#upgrade-bundled-postgresql-to-19).
Verify the database, vector extension, application readiness and exact-digest
vulnerability report before accepting the cutover.
