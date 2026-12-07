#!/bin/bash
# Reproduces the libsystemd checks recorded in ../DESIGN.md (section "Verified libsystemd behaviour").
# Runs every check on systemd 245 (Ubuntu 20.04) and systemd 255 (Ubuntu 24.04).
# Usage: ./run.sh   (needs Docker)
set -euo pipefail
cd "$(dirname "$0")"
docker build -q -t async-journal-verify -f Dockerfile . >/dev/null
docker build -q -t async-journal-verify-255 -f Dockerfile.newer . >/dev/null

for img in async-journal-verify async-journal-verify-255; do
    docker run --rm -v "$PWD":/work "$img" bash -c '
        set -e
        L=$(pkg-config --cflags --libs libsystemd)
        for p in dump seek_filter tail; do gcc -o /tmp/$p $p.c $L; done
        gcc -o /tmp/corrupt corrupt.c
        gen() { ./make-journal.sh "$@" >/dev/null 2>&1; }
        echo "################ systemd $(pkg-config --modversion libsystemd)"

        echo "== 1. Namespace subfolders"
        MID=00112233445566778899aabbccddeeff
        mkdir -p /tmp/root/$MID /tmp/root/$MID.ns1
        gen default 3 1000000000000000 /tmp/root/$MID/system.journal
        gen ns1     3 1000000000500000 /tmp/root/$MID.ns1/system.journal
        echo "-- parent folder:";    /tmp/dump /tmp/root
        echo "-- namespace folder:"; /tmp/dump /tmp/root/$MID.ns1

        echo "== 2. Filter before/after seek"
        mkdir -p /tmp/sf && gen e 10 1000000000000000 /tmp/sf/test.journal
        /tmp/seek_filter /tmp/sf

        echo "== 3. Tail: seek_tail + previous + next"
        echo "-- no filter:        $(/tmp/tail /tmp/sf)"
        echo "-- filter a.service: $(/tmp/tail /tmp/sf _SYSTEMD_UNIT=a.service)"

        echo "== 4. Corrupted entry 5"
        for mode in type size data; do
            rm -rf /tmp/c && mkdir /tmp/c && gen e 10 1000000000000000 /tmp/c/test.journal
            /tmp/corrupt /tmp/c/test.journal 1000000005000000 $mode MESSAGE=e-5
            echo "-- no filter:";        /tmp/dump /tmp/c
            echo "-- filter b.service:"; /tmp/dump /tmp/c _SYSTEMD_UNIT=b.service
        done
    '
done
