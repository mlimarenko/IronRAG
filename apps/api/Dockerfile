# syntax=docker/dockerfile:1.29.0

# ── Stage 0: canonical manifest inputs ─────────────────────────────────
# BuildKit keys a COPY layer on the source file mode. The k8s checkout runs
# with umask 0000 (0666) and the external runner with 0644, so the raw
# context produced two seed layers for identical bytes and the dependency
# cache alternated between them on every runner change. Pin the modes here;
# the builder keys on this stage's output instead of the checkout.
FROM scratch AS build-inputs
COPY --chmod=0644 Cargo.toml Cargo.lock rust-toolchain.toml /workspace/
COPY --chmod=0644 apps/api/Cargo.toml /workspace/apps/api/Cargo.toml
COPY --chmod=0644 crates/contracts/Cargo.toml /workspace/crates/contracts/Cargo.toml

FROM scratch AS backend-sources
# Explicit destinations avoid inheriting parent directory modes from the checkout.
COPY --chmod=u=rwX,go=rX apps/api/build.rs /workspace/apps/api/
COPY --chmod=u=rwX,go=rX apps/api/src/ /workspace/apps/api/src/
COPY --chmod=u=rwX,go=rX apps/api/migrations/ /workspace/apps/api/migrations/
COPY --chmod=u=rwX,go=rX apps/api/ops/ /workspace/apps/api/ops/
COPY --chmod=u=rwX,go=rX crates/contracts/build.rs /workspace/crates/contracts/
COPY --chmod=u=rwX,go=rX crates/contracts/src/ /workspace/crates/contracts/src/

# ── Stage 1: Rust builder ──────────────────────────────────────────────
FROM docker.io/library/buildpack-deps:trixie AS builder

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
WORKDIR /workspace
COPY --from=build-inputs /workspace/rust-toolchain.toml ./
RUN set -eux; \
    channel="$(sed -n 's/^channel = "\([^"]*\)"$/\1/p' rust-toolchain.toml)"; \
    test -n "$channel"; \
    arch="$(dpkg --print-architecture)"; \
    case "$arch" in \
        'amd64') rustArch='x86_64-unknown-linux-gnu'; rustupSha256='dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13'; ;; \
        'arm64') rustArch='aarch64-unknown-linux-gnu'; rustupSha256='62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125'; ;; \
        *) echo >&2 "unsupported architecture: $arch"; exit 1; ;; \
    esac; \
    url="https://static.rust-lang.org/rustup/archive/1.29.4/${rustArch}/rustup-init"; \
    curl -fsSL --retry 5 --retry-all-errors "$url" -o /tmp/rustup-init; \
    echo "${rustupSha256}  /tmp/rustup-init" | sha256sum -c -; \
    chmod +x /tmp/rustup-init; \
    /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain "$channel" --default-host "${rustArch}"; \
    rm -f /tmp/rustup-init; \
    rustup component add rustfmt clippy; \
    test "$(rustc --version | awk '{print $2}')" = "$channel"; \
    cargo --version

ARG WILD_VERSION=0.11.0
ARG WILD_SHA256=25012a78de164686f552b7703b5d0223adab4829c79cd1fb351108221d61c7d8
RUN apt-get update \
  && apt-get upgrade -y \
  && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates clang curl \
  && curl -fsSL --connect-timeout 30 --max-time 300 --retry 5 --retry-delay 5 --retry-all-errors "https://github.com/wild-linker/wild/releases/download/${WILD_VERSION}/wild-linker-${WILD_VERSION}-x86_64-unknown-linux-gnu.tar.gz" -o /tmp/wild.tgz \
  && echo "${WILD_SHA256}  /tmp/wild.tgz" | sha256sum -c - \
  && tar -xzf /tmp/wild.tgz -C /tmp \
  && install -m 0755 "/tmp/wild-linker-${WILD_VERSION}-x86_64-unknown-linux-gnu/wild" /usr/local/bin/wild \
  && wild --version \
  && rm -rf /tmp/wild.tgz "/tmp/wild-linker-${WILD_VERSION}-x86_64-unknown-linux-gnu" \
  && rm -rf /var/lib/apt/lists/*

# Bound Cargo concurrency and keep LLVM partitions small inside the existing
# CI memory limit. Optimization remains at the release profile's level.
ENV RUSTFLAGS="-C linker=clang -C link-arg=--ld-path=/usr/local/bin/wild" \
    CARGO_INCREMENTAL=0 \
    CARGO_BUILD_JOBS=1 \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=256

# BuildKit cache mounts live in the job container and start empty on every
# fresh CI worker, so compiled third-party crates must be a real layer the
# registry cache can import. Only manifests, the lock and the toolchain key it,
# copied through the mode-canonical stage above: a raw COPY also keys on the
# checkout umask, which differs between runner families. The external crates
# are compiled against stubs of the workspace targets, and the stubs are
# replaced by real source below and cleaned before use.
# CARGO_FEATURES is an opt-in build-arg for diagnostic builds (e.g. `heap-profile`
# wires dhat-rs as the global allocator). Empty by default → stock build. Pass
# `--build-arg CARGO_FEATURES=heap-profile` to produce a profiling image; see
# docs/perf/README.md. It is declared here so a feature change rekeys this layer
# and the priming compile resolves exactly the crates the real build will use.
ARG CARGO_FEATURES=
COPY --from=build-inputs /workspace/ ./
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=ironrag-cargo-reg,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=ironrag-cargo-git,sharing=locked \
    mkdir -p apps/api/src/bin/ironrag_extract apps/api/src/bin/ironrag_maintenance \
        crates/contracts/src \
 && printf 'fn main() {}\n' > apps/api/build.rs \
 && : > apps/api/src/lib.rs \
 && printf 'fn main() {}\n' > apps/api/src/main.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/ironrag_extract/main.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/ironrag_cli.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/emit_openapi.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/ironrag_maintenance/main.rs \
 && : > crates/contracts/src/lib.rs \
 && cargo build --locked --release --jobs 2 -p ironrag-backend \
      $(if [ -n "${CARGO_FEATURES}" ]; then echo "--features ${CARGO_FEATURES}"; fi) \
      --bin ironrag-backend \
      --bin ironrag-cli \
      --bin ironrag-emit-openapi \
      --bin ironrag-maintenance \
      --bin ironrag-extract

# Normalize source modes too: runner umask must not invalidate the library.
COPY --from=backend-sources /workspace/ ./

# Clean the stubs before compiling the real library. Keep its artifacts in
# the exported layer; a fresh BuildKit worker has empty cache mounts.
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=ironrag-cargo-reg,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=ironrag-cargo-git,sharing=locked \
    cargo clean --release -p ironrag-backend -p ironrag-contracts \
 && cargo build --locked --release --jobs 2 -p ironrag-backend --lib \
      $(if [ -n "${CARGO_FEATURES}" ]; then echo "--features ${CARGO_FEATURES}"; fi)

# Only the executable crates expand option_env!("APP_VERSION").
ARG APP_VERSION

RUN --mount=type=cache,target=/usr/local/cargo/registry,id=ironrag-cargo-reg,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=ironrag-cargo-git,sharing=locked \
    if [ -z "$(printf '%s' "${APP_VERSION}" | tr -d '[:space:]')" ]; then \
      echo "APP_VERSION is blank: this image would report an unidentifiable build at /v1/version." >&2; \
      echo "Pass the release tag or commit, for example:" >&2; \
      echo "  IRONRAG_VERSION=\$(git describe --always --abbrev=40 --dirty --match '')" >&2; \
      echo "  docker compose build backend," >&2; \
      echo "or docker build --build-arg APP_VERSION=<tag-or-commit>." >&2; \
      exit 1; \
    fi \
 && cargo build --locked --release --jobs 2 -p ironrag-backend \
      $(if [ -n "${CARGO_FEATURES}" ]; then echo "--features ${CARGO_FEATURES}"; fi) \
      --bin ironrag-backend \
      --bin ironrag-cli \
      --bin ironrag-emit-openapi \
      --bin ironrag-maintenance \
      --bin ironrag-extract \
 && mkdir -p /out \
 && for bin in ironrag-backend ironrag-cli ironrag-emit-openapi ironrag-maintenance ironrag-extract; do \
      LC_ALL=C grep -aFq -- "$APP_VERSION" "target/release/$bin" || exit 1; \
      cp "target/release/$bin" /out/ || exit 1; \
    done

# ── Stage 2: pinned Debian SQLite package acquisition ──────────────────
# Until trixie fixes Debian #1152790, use the verified sid package from
# snapshot.debian.org. The live sid index drops superseded versions.
FROM docker.io/library/buildpack-deps:trixie AS sqlite-package
RUN mkdir -p /out \
    && curl -fsSL --connect-timeout 30 --max-time 300 --retry 5 \
        https://snapshot.debian.org/file/3497aa47974951a3d9385beb9bd7f4559a13a4f5 -o /out/libsqlite3-0.deb \
    && echo "ffc824ffcf0031d997987da0fcca9991bf0e58b650e96f7f1625bef18d1ebfb0  /out/libsqlite3-0.deb" | sha256sum -c -

# ── Stage 3: native parsing runtime; image recognition uses LLM Vision ──
FROM debian:trixie-slim AS runtime
WORKDIR /app
COPY --from=sqlite-package /out/libsqlite3-0.deb /tmp/libsqlite3-0.deb
# Minimum trixie-security fixes for CVE-2026-124851, CVE-2026-136270 and CVE-2026-150246.
RUN apt-get update && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends \
        adduser ca-certificates libssl3t64 libstdc++6 util-linux procps \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libzstd1)" ge "1.5.7+dfsg-1+deb13u1" \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libc-bin)" ge "2.41-12+deb13u6" \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libc6)" ge "2.41-12+deb13u6" \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' login.defs)" ge "1:4.17.5-0+deb13u1" \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' passwd)" ge "1:4.17.5-0+deb13u1" \
    && test "$(dpkg-deb -f /tmp/libsqlite3-0.deb Source)" = "sqlite3" \
    && test "$(dpkg-deb -f /tmp/libsqlite3-0.deb Version)" = "3.55.0-1" \
    && test "$(dpkg-deb -f /tmp/libsqlite3-0.deb Architecture)" = amd64 \
    && dpkg -i /tmp/libsqlite3-0.deb \
    && rm -f /tmp/libsqlite3-0.deb \
    && test "$(dpkg-query -W -f='${Version}' libsqlite3-0)" = "3.55.0-1" \
    && test "$(dpkg-query -W -f='${Source}' libsqlite3-0)" = "sqlite3" \
    && apt-get check \
    && rm -rf /var/lib/apt/lists/* \
    && adduser --disabled-password --gecos "" appuser \
    && mkdir -p /var/lib/ironrag/content-storage \
    && chown -R appuser:appuser /app /var/lib/ironrag
COPY --from=builder /out/ /usr/local/bin/
COPY apps/api/migrations /app/migrations
COPY apps/api/docker/runtime-entrypoint.sh /usr/local/bin/runtime-entrypoint.sh
RUN chmod +x /usr/local/bin/runtime-entrypoint.sh \
    && test -x /bin/kill \
    && ldd /usr/local/bin/ironrag-extract \
    && ! ldd /usr/local/bin/ironrag-extract | grep -q 'not found' \
    && ldd /usr/lib/x86_64-linux-gnu/liblastlog2.so.2 | grep -q 'libsqlite3\.so\.0' \
    && ! ldd /usr/lib/x86_64-linux-gnu/liblastlog2.so.2 | grep -q 'not found'
ENV HOME=/home/appuser \
    IRONRAG_XBERG_EXTRACT_BIN=ironrag-extract
USER appuser

# Baked runtime tuning (image default; override per-deployment via env if needed):
#  - _RJEM_MALLOC_CONF: jemalloc background-decay thread returns freed pages to
#    the OS so RSS tracks the live working set. Set here rather than in Rust
#    source because the `malloc_conf` symbol needs `#[export_name]` (unsafe),
#    which the crate's forbid(unsafe_code) lint rejects. tikv-jemallocator reads
#    the `_rjem_`-prefixed name.
#  - TOKIO_WORKER_THREADS: cap the async runtime pool so thread stacks don't
#    scale with host core count on large machines.
#  - RUST_BACKTRACE: full panic backtraces in logs for operator diagnosis.
ENV _RJEM_MALLOC_CONF=background_thread:true,narenas:4,dirty_decay_ms:1000,muzzy_decay_ms:1000 \
    TOKIO_WORKER_THREADS=8 \
    RUST_BACKTRACE=full

EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=5 \
  CMD ["ironrag-cli", "probe", "--endpoint", "health"]
ENTRYPOINT ["/usr/local/bin/runtime-entrypoint.sh"]
CMD ["ironrag-backend"]
