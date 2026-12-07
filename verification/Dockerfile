# Ubuntu 20.04 ships systemd 245, the minimum version this library supports.
FROM ubuntu:20.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        gcc libc6-dev libsystemd-dev pkg-config systemd systemd-journal-remote \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /work
