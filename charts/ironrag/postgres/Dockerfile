FROM docker.io/pgvector/pgvector:0.8.7-pg19-bookworm AS postgres

ARG PERL_VERSION=5.36.0-7+deb12u4
ARG APT_VERSION=2.6.2
ARG OPENSSL_VERSION=3.0.22-1~deb12u2
ARG LIBPCRE2_VERSION=10.42-1+deb12u2
ARG LIBPAM_VERSION=1.5.2-6+deb12u3
ARG ZSTD_VERSION=1.5.4+dfsg2-5+deb12u1
ARG ZLIB_VERSION=1:1.2.13.dfsg-1+deb12u1
ARG GLIBC_VERSION=2.36-9+deb12u15
ARG UTIL_LINUX_VERSION=2.38.1-5+deb12u4
ARG SHADOW_VERSION=1:4.13.1+dfsg1-0+deb12u1

# The image runs as uid 999, so the entrypoint never needs gosu. Remove the
# base image's Go 1.24.6 gosu binary: it is unused and carries a stdlib CVE.
RUN set -eu; \
    rm -f /usr/local/bin/gosu; \
    dpkg-query -W -f='${Package}\t${Architecture}\t${Version}\n' > /tmp/packages.before; \
    LC_ALL=C sort -o /tmp/packages.before /tmp/packages.before; \
    sha256sum /usr/lib/postgresql/19/bin/postgres \
        /usr/lib/postgresql/19/lib/vector.so \
        /usr/share/postgresql/19/extension/vector.control \
        /usr/lib/x86_64-linux-gnu/libpq.so.5 > /tmp/runtime.before; \
    set -- \
        "perl=${PERL_VERSION}" "perl-base=${PERL_VERSION}" \
        "perl-modules-5.36=${PERL_VERSION}" "libperl5.36=${PERL_VERSION}" \
        "apt=${APT_VERSION}" "libapt-pkg6.0=${APT_VERSION}" \
        "openssl=${OPENSSL_VERSION}" "libssl3=${OPENSSL_VERSION}" \
        "libpcre2-8-0=${LIBPCRE2_VERSION}" \
        "libpam-modules=${LIBPAM_VERSION}" "libpam-modules-bin=${LIBPAM_VERSION}" \
        "libpam-runtime=${LIBPAM_VERSION}" "libpam0g=${LIBPAM_VERSION}" \
        "libzstd1=${ZSTD_VERSION}" "zstd=${ZSTD_VERSION}" \
        "zlib1g=${ZLIB_VERSION}" \
        "libc-bin=${GLIBC_VERSION}" "libc-l10n=${GLIBC_VERSION}" \
        "libc6=${GLIBC_VERSION}" "locales=${GLIBC_VERSION}" \
        "login=${SHADOW_VERSION}" "passwd=${SHADOW_VERSION}" \
        "bsdutils=1:${UTIL_LINUX_VERSION}" \
        "libblkid1=${UTIL_LINUX_VERSION}" "libfdisk1=${UTIL_LINUX_VERSION}" \
        "libmount1=${UTIL_LINUX_VERSION}" "libsmartcols1=${UTIL_LINUX_VERSION}" \
        "libuuid1=${UTIL_LINUX_VERSION}" "mount=${UTIL_LINUX_VERSION}" \
        "util-linux=${UTIL_LINUX_VERSION}" "util-linux-extra=${UTIL_LINUX_VERSION}"; \
    apt-get update; \
    apt-get install -y --no-install-recommends --only-upgrade "$@"; \
    for pinned do \
        package="${pinned%%=*}"; \
        expected="${pinned#*=}"; \
        test "$(dpkg-query -W -f='${db:Status-Status}' "$package")" = installed; \
        installed="$(dpkg-query -W -f='${Version}' "$package")"; \
        dpkg --compare-versions "$installed" eq "$expected"; \
        printf '%s\n' "$package" >> /tmp/packages.changing; \
        printf '%s=%s\n' "$package" "$installed"; \
    done; \
    set -- gnupg gpg gpg-wks-client gpg-wks-server libsqlite3-0; \
    apt-get purge -y "$@"; \
    for removed do \
        test "$(dpkg-query -W -f='${db:Status-Status}' "$removed" 2>/dev/null || true)" != installed; \
        printf '%s\n' "$removed" >> /tmp/packages.changing; \
    done; \
    dpkg-query -W -f='${Package}\t${Architecture}\t${Version}\n' > /tmp/packages.after; \
    LC_ALL=C sort -o /tmp/packages.after /tmp/packages.after; \
    for snapshot in before after; do \
        awk 'NR == FNR { allowed[$1] = 1; next } !($1 in allowed)' \
            /tmp/packages.changing "/tmp/packages.${snapshot}" > "/tmp/protected.${snapshot}"; \
    done; \
    cmp /tmp/protected.before /tmp/protected.after; \
    sha256sum -c /tmp/runtime.before; \
    case "$(postgres --version)" in \
        'postgres (PostgreSQL) 19.0'|'postgres (PostgreSQL) 19.0 '*) ;; \
        *) exit 1 ;; \
    esac; \
    grep -Eq "^default_version[[:space:]]*=[[:space:]]*'0[.]8[.]7'[[:space:]]*$" \
        /usr/share/postgresql/19/extension/vector.control; \
    rm -rf /var/lib/apt/lists/*; \
    rm -f /tmp/packages.before /tmp/packages.after /tmp/packages.changing \
        /tmp/protected.before /tmp/protected.after /tmp/runtime.before

ARG CI_COMMIT_SHA
RUN case "$CI_COMMIT_SHA" in ''|*[!0-9a-f]*) exit 1 ;; esac \
    && case "${#CI_COMMIT_SHA}" in 40|64) ;; *) exit 1 ;; esac

LABEL org.opencontainers.image.source="https://github.com/mlimarenko/IronRAG" \
      org.opencontainers.image.revision=$CI_COMMIT_SHA

USER 999:999
