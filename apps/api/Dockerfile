# syntax=docker/dockerfile:1.7

# ── Stage 1: Rust builder ──────────────────────────────────────────────
# rust:1.100.0-bookworm
FROM rust@sha256:ade39a710ef85f3506cffcfec3e8a24ba090badef1dff2fb798f71d878833fea AS builder
WORKDIR /workspace

# Wild 0.9.0 linker for fast native-speed dockerfile builds (~2x mold on incremental link).
ARG WILD_VERSION=0.9.0
ARG WILD_SHA256=deb6ee0e5caec798053ec4aafaba042e20a8edf91f08cb4d36268571cc628d3b
RUN apt-get update \
  && apt-get upgrade -y \
  && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates clang curl \
  && if curl -fsSL --connect-timeout 30 --max-time 300 --retry 5 --retry-delay 5 --retry-all-errors "https://github.com/wild-linker/wild/releases/download/${WILD_VERSION}/wild-linker-${WILD_VERSION}-x86_64-unknown-linux-gnu.tar.gz" -o /tmp/wild.tgz; then \
       echo "${WILD_SHA256}  /tmp/wild.tgz" | sha256sum -c - \
       && tar -xzf /tmp/wild.tgz -C /tmp \
       && install -m 0755 "/tmp/wild-linker-${WILD_VERSION}-x86_64-unknown-linux-gnu/wild" /usr/local/bin/wild; \
     else \
       status="$?"; \
       echo "wild download failed (status ${status}); using system ld fallback" >&2 \
       && ln -s /usr/bin/ld /usr/local/bin/wild; \
     fi \
  && rm -rf /tmp/wild.tgz "/tmp/wild-linker-${WILD_VERSION}-x86_64-unknown-linux-gnu" \
  && rm -rf /var/lib/apt/lists/*

# Bound Cargo concurrency and keep LLVM partitions small inside the existing
# CI memory limit. Optimization remains at the release profile's level.
# RUSTUP_TOOLCHAIN pins rustup to the toolchain already baked into the base
# image and short-circuits the `rust-toolchain.toml` channel re-validation,
# which otherwise reaches static.rust-lang.org on every build. That fetch can
# hang for the full rustup timeout in sandboxes with a dead IPv6 egress route,
# so the build must not depend on it — the base image is the source of truth
# for the toolchain version (asserted below against the digest-pinned image).
ENV CARGO_HOME=/usr/local/cargo \
    RUSTUP_TOOLCHAIN=1.100.0 \
    RUSTFLAGS="-C linker=clang -C link-arg=--ld-path=/usr/local/bin/wild" \
    CARGO_INCREMENTAL=0 \
    CARGO_BUILD_JOBS=1 \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=256

# Gate the build on the compiler the base image actually activates. The FROM
# digest fixes what is installed and RUSTUP_TOOLCHAIN selects it, but a drift
# there would otherwise ship an artefact built by some other rustc despite the
# expected 1.100.0 builder image. This runs before the dependency layer so a
# drifted toolchain cannot prime it.
RUN test "$(rustc --version | awk '{print $2}')" = "1.100.0"

# BuildKit cache mounts live in the job container and start empty on every
# fresh CI worker, so compiled third-party crates must be a real layer the
# registry cache can import. Only manifests, the lock and the toolchain key it:
# the external crates are compiled against stubs of the workspace targets, and
# the stubs are replaced by real source below and cleaned before use.
# CARGO_FEATURES is an opt-in build-arg for diagnostic builds (e.g. `heap-profile`
# wires dhat-rs as the global allocator). Empty by default → stock build. Pass
# `--build-arg CARGO_FEATURES=heap-profile` to produce a profiling image; see
# docs/perf/README.md. It is declared here so a feature change rekeys this layer
# and the priming compile resolves exactly the crates the real build will use.
ARG CARGO_FEATURES=
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY apps/api/Cargo.toml apps/api/Cargo.toml
COPY crates/contracts/Cargo.toml crates/contracts/Cargo.toml
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=ironrag-cargo-reg,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=ironrag-cargo-git,sharing=locked \
    mkdir -p apps/api/src/bin/ironrag_extract apps/api/src/bin/ironrag_maintenance \
        apps/api/benchmarks/grounded_query/lexical_replay crates/contracts/src \
 && printf 'fn main() {}\n' > apps/api/build.rs \
 && : > apps/api/src/lib.rs \
 && printf 'fn main() {}\n' > apps/api/src/main.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/ironrag_extract/main.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/ironrag_cli.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/emit_openapi.rs \
 && printf 'fn main() {}\n' > apps/api/src/bin/ironrag_maintenance/main.rs \
 && printf 'fn main() {}\n' > apps/api/benchmarks/grounded_query/lexical_replay/main.rs \
 && : > crates/contracts/src/lib.rs \
 && cargo build --locked --release -p ironrag-backend \
      $(if [ -n "${CARGO_FEATURES}" ]; then echo "--features ${CARGO_FEATURES}"; fi) \
      --bin ironrag-backend \
      --bin ironrag-cli \
      --bin ironrag-emit-openapi \
      --bin ironrag-maintenance \
      --bin ironrag-extract

# Copy the whole source tree once. BuildKit preserves the context mtime, so a
# path package's freshness cannot decide whether its artefacts are current; the
# real build cleans both workspace packages and relinks all five binaries.
COPY . .

# The build identity is baked into the binaries by option_env!("APP_VERSION") at
# compile time and served at /v1/version. No default: an unset value must stop
# the build rather than ship a placeholder that reads like a real release, and
# the gate below enforces that before the real compile. Declared here, after the
# dependency layer, because every later RUN is keyed on it while the external
# crates are not an input to it.
ARG APP_VERSION
ENV APP_VERSION=${APP_VERSION}

ARG CACHEBUST=0
# No `target/` cache mount: the compiled dependencies must reach the image
# layer, not the job container. CARGO_INCREMENTAL=0 + wild keep the relink of
# the five binaries cheap once the workspace packages are cleaned.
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
 && echo "Cache bust: ${CACHEBUST}" \
 && cargo clean --release -p ironrag-backend -p ironrag-contracts \
 && cargo build --locked --release -p ironrag-backend \
      $(if [ -n "${CARGO_FEATURES}" ]; then echo "--features ${CARGO_FEATURES}"; fi) \
      --bin ironrag-backend \
      --bin ironrag-cli \
      --bin ironrag-emit-openapi \
      --bin ironrag-maintenance \
      --bin ironrag-extract \
 && mkdir -p /out \
 && cp target/release/ironrag-backend /out/ \
 && cp target/release/ironrag-cli /out/ \
 && cp target/release/ironrag-emit-openapi /out/ \
 && cp target/release/ironrag-maintenance /out/ \
 && cp target/release/ironrag-extract /out/

# ── Stage 2: pinned Debian SQLite package acquisition ──────────────────
# trixie ships libsqlite3-0 3.46.1-7+deb13u2; Debian still marks it vulnerable
# to CVE-2026-119373/119374/119379 (source bug #1152790). The fix is in
# unstable 3.54.1-2. Fetch that exact package from Debian's signed archive in a
# throwaway stage: no sid source or index reaches the runtime image, and the
# sha256 pins the bytes, so a removed or changed package fails the build
# instead of silently resolving another version. Delete this stage and the
# runtime install once trixie ships the fix.
FROM debian@sha256:62bd423aeee912639ca8ee681c2b762cb3e25137e0a92b20be455898a9f034ad AS sqlite-package
ARG SQLITE_VERSION=3.54.1-2
ARG SQLITE_SHA256=7789bf0b2338b781de388d83d7c473f9386c9ef638af110b5c1b3d1debb36f00
RUN printf '%s\n' \
        'Types: deb' \
        'URIs: http://deb.debian.org/debian' \
        'Suites: sid' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        > /etc/apt/sources.list.d/debian-sid.sources \
    && apt-get update \
    && mkdir -p /out \
    && cd /out \
    && apt-get download "libsqlite3-0=${SQLITE_VERSION}" \
    && echo "${SQLITE_SHA256}  libsqlite3-0_${SQLITE_VERSION}_amd64.deb" | sha256sum -c - \
    && test "$(dpkg-deb -f "libsqlite3-0_${SQLITE_VERSION}_amd64.deb" Version)" = "${SQLITE_VERSION}" \
    && test "$(dpkg-deb -f "libsqlite3-0_${SQLITE_VERSION}_amd64.deb" Architecture)" = amd64 \
    && mv "libsqlite3-0_${SQLITE_VERSION}_amd64.deb" /out/libsqlite3-0.deb \
    && rm -rf /var/lib/apt/lists/*

# ── Stage 3: native parsing runtime; image recognition uses LLM Vision ──
FROM debian@sha256:62bd423aeee912639ca8ee681c2b762cb3e25137e0a92b20be455898a9f034ad AS runtime
WORKDIR /app
ARG APT_CACHEBUST=20261022
COPY --from=sqlite-package /out/libsqlite3-0.deb /tmp/libsqlite3-0.deb
# trixie main still ships libzstd1 1.5.7+dfsg-1; trixie-security publishes the
# CVE-2026-124851 fix as 1.5.7+dfsg-1+deb13u1. apt-get upgrade remains the only
# installer, and the floor below fails the build instead of shipping the
# vulnerable revision while any later security revision still passes.
RUN echo "apt cache bust: ${APT_CACHEBUST}" \
    && apt-get update && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends \
        adduser ca-certificates libssl3t64 libstdc++6 util-linux procps \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libzstd1)" ge "1.5.7+dfsg-1+deb13u1" \
    && dpkg -i /tmp/libsqlite3-0.deb \
    && rm -f /tmp/libsqlite3-0.deb \
    && test "$(dpkg-query -W -f='${Version}' libsqlite3-0)" = "3.54.1-2" \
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
