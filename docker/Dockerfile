# Test image for async-journal. Built once per supported systemd version:
#   BASE=ubuntu:20.04 (systemd 245), ubuntu:24.04 (255), ubuntu:26.10 (newest release).
# The justfile passes BASE pinned by digest; see PLAN.md section 3.1.
ARG BASE

# `just` runs the checks inside the container too. It is built once, as a static
# musl binary, so the same binary runs on every base image regardless of its glibc.
FROM rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS just
# just depends on blake3, which compiles C code; musl-gcc builds it for the musl target.
RUN apt-get update \
    && apt-get install -y --no-install-recommends musl-tools \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add "$(uname -m)-unknown-linux-musl" \
    && export "CC_$(uname -m)_unknown_linux_musl=musl-gcc" \
    && cargo install --locked just@1.59.0 --target "$(uname -m)-unknown-linux-musl" --root /opt/just

FROM ${BASE}
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates gcc libc6-dev pkg-config libsystemd-dev \
        systemd systemd-journal-remote util-linux valgrind strace \
    && rm -rf /var/lib/apt/lists/*
COPY --from=just /opt/just/bin/just /usr/local/bin/just

# journald without rate limiting (every test process shares one rate-limit key
# without systemd as PID 1), with persistent storage, for the default namespace
# and for each namespace the tests use.
COPY journald.conf /etc/systemd/journald.conf
RUN for ns in ns1 rot1 rot2 rot3; do cp /etc/systemd/journald.conf "/etc/systemd/journald@$ns.conf"; done \
    && mkdir -p /var/log/journal \
    && useradd --create-home tester

WORKDIR /src
