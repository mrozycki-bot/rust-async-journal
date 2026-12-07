#!/bin/bash
# Usage: make-journal.sh TAG COUNT FIRST_REALTIME_USEC OUTPUT.journal
#
# Writes COUNT entries to a native journal file through systemd-journal-remote.
# Entry i has:
#   MESSAGE=TAG-i, PRIORITY=i%8, _SYSTEMD_UNIT=a.service (even i) or b.service (odd i),
#   __REALTIME_TIMESTAMP=FIRST_REALTIME_USEC + i*1000000
set -euo pipefail
tag=$1 count=$2 first=$3 out=$4
boot=0123456789abcdef0123456789abcdef
for ((i = 0; i < count; i++)); do
    if ((i % 2 == 0)); then unit=a.service; else unit=b.service; fi
    printf '__REALTIME_TIMESTAMP=%d\n' $((first + i * 1000000))
    printf '__MONOTONIC_TIMESTAMP=%d\n' $((1000000 + i * 1000000))
    printf '_BOOT_ID=%s\n' "$boot"
    printf 'MESSAGE=%s-%d\n' "$tag" "$i"
    printf 'PRIORITY=%d\n' $((i % 8))
    printf '_SYSTEMD_UNIT=%s\n' "$unit"
    printf '\n'
done | /lib/systemd/systemd-journal-remote --compress=no --output="$out" -
