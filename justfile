# Every automated check of this repository runs through a recipe here
# (CONTRIBUTING.md section 6). Recipes whose names start with `_` run inside a
# test container; the others run on the host and need only Docker and just.

# The test images: one per supported systemd version, base images pinned by
# digest (multi-architecture index digests, so they work on amd64 and arm64).
base_245 := "ubuntu:20.04@sha256:8feb4d8ca5354def3d8fce243717141ce31e2c428701f6682bd2fafe15388214"
base_255 := "ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391"
base_latest := "ubuntu:26.10@sha256:29ac5e68db830ab61b7d77c1ffdb78c73f0631de88a5d77bf4399868f64f38dd"

# List the recipes.
default:
    @just --list

# Build the test image for one systemd version: 245, 255 or latest.
image version:
    docker build --quiet --tag async-journal:{{ version }} \
        --build-arg BASE={{ if version == "245" { base_245 } else if version == "255" { base_255 } else if version == "latest" { base_latest } else { error("unknown image '" + version + "': use 245, 255 or latest") } }} \
        --file docker/Dockerfile docker > /dev/null

# After reviewing a change in libsystemd's behaviour, record it with `just verify-update`.
# Run the libsystemd checks on every image (or one) and fail if results differ from verification/results/.
verify version="all":
    just _verify-run "{{ version }}" check

# Run the checks like `verify`, then record the results as the new expected results.
verify-update version="all":
    just _verify-run "{{ version }}" update

# On the host: run the checks; mode `check` compares, mode `update` records.
_verify-run version mode:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "{{ version }}" = all ]; then versions="245 255 latest"; else versions="{{ version }}"; fi
    results="{{ justfile_directory() }}/verification/results"
    out=$(mktemp -d)
    trap 'rm -rf "$out"' EXIT
    # Removes what differs between two runs of identical behaviour: random machine,
    # boot and file IDs (32 hex digits), archive file names, Valgrind's process IDs,
    # and the CPU architecture.
    normalize() {
        sed -E -e 's/[0-9a-f]{32}/<id>/g' -e 's/system@[^ ]*\.journal/system@<archive>.journal/g' \
            -e 's/==[0-9]+==/==<pid>==/g' -e 's/, (aarch64|x86_64)$/, <arch>/'
    }
    changed=0
    record() {
        normalize < "$out/$1.txt" > "$out/$1.normalized"
        if [ "{{ mode }}" = update ]; then
            cp "$out/$1.normalized" "$results/expected-$1.txt"
            echo "recorded $results/expected-$1.txt"
        elif ! diff -u "$results/expected-$1.txt" "$out/$1.normalized"; then
            echo "!!!!!!!! $1: the results differ from verification/results/expected-$1.txt" >&2
            changed=1
        fi
    }
    for v in $versions; do
        just image "$v"
        echo "################ image $v"
        # /run is a tmpfs, as on a real system: journald refuses to delete its runtime
        # journal from a disk file system, and would then never move to /var/log/journal.
        docker run --rm --tmpfs /run --volume "{{ justfile_directory() }}":/src:ro "async-journal:$v" just _verify \
            | tee "$out/$v.txt"
        record "$v"
    done
    if [ "{{ version }}" = all ]; then
        # V19, cross-version: an XZ-compressed journal (as a backup from another system
        # might be) read by systemd 245, the only version where XZ honours the data
        # threshold. Written by 255 in the non-compact format without keyed hashes,
        # which 245 can read (245 skips files with features it doesn't know).
        echo "################ V19 cross-version: XZ file written by 255, read by 245"
        vol=async-journal-verify-xz
        docker volume rm --force "$vol" > /dev/null
        docker volume create "$vol" > /dev/null
        docker run --rm --volume "$vol":/xz --volume "{{ justfile_directory() }}":/src:ro async-journal:255 bash -c \
            'gcc -Wall -Wextra -Werror -o /tmp/v19 verification/v19_large.c $(pkg-config --cflags --libs libsystemd) && SYSTEMD_JOURNAL_COMPRESS=XZ SYSTEMD_JOURNAL_COMPACT=0 SYSTEMD_JOURNAL_KEYED_HASH=0 /tmp/v19 write yes /xz/files && chmod -R a+rX /xz' \
            | tee "$out/cross-xz.txt"
        docker run --rm --volume "$vol":/xz:ro --volume "{{ justfile_directory() }}":/src:ro async-journal:245 bash -c \
            'gcc -Wall -Wextra -Werror -o /tmp/v19 verification/v19_large.c $(pkg-config --cflags --libs libsystemd) && /tmp/v19 read /xz/files' \
            | tee -a "$out/cross-xz.txt"
        docker volume rm "$vol" > /dev/null
        record cross-xz
    fi
    if [ "$changed" = 1 ]; then
        echo "libsystemd behaved differently from the recorded results (diffs above)." >&2
        echo "If the change is expected, update DESIGN.md section 6 and run: just verify-update" >&2
        exit 1
    fi

# Inside a container: compile and run every check in verification/.
_verify:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "systemd $(pkg-config --modversion libsystemd), $(. /etc/os-release; echo "$PRETTY_NAME"), $(uname -m)"
    bin=/tmp/verify-bin
    mkdir -p "$bin"
    libs=$(pkg-config --cflags --libs libsystemd)
    for c in verification/*.c; do
        gcc -Wall -Wextra -Werror -o "$bin/$(basename "$c" .c)" "$c" $libs
    done
    gen() { just _make-journal "$@" > /dev/null; }

    echo "== 6.1 Namespace subfolders"
    mid=00112233445566778899aabbccddeeff
    mkdir -p /tmp/root/$mid /tmp/root/$mid.ns1
    gen default 3 1000000000000000 /tmp/root/$mid/system.journal
    gen ns1     3 1000000000500000 /tmp/root/$mid.ns1/system.journal
    echo "-- parent folder:";    "$bin/dump" /tmp/root
    echo "-- namespace folder:"; "$bin/dump" /tmp/root/$mid.ns1

    echo "== 6.2 Filter before/after seek"
    mkdir -p /tmp/sf && gen e 10 1000000000000000 /tmp/sf/test.journal
    "$bin/seek_filter" /tmp/sf

    echo "== 6.3 Tail: seek_tail + previous + next"
    echo "-- no filter:        $("$bin/tail" /tmp/sf)"
    echo "-- filter a.service: $("$bin/tail" /tmp/sf _SYSTEMD_UNIT=a.service)"

    echo "== 6.4 and V8: corrupted entry 5"
    for mode in type size data; do
        rm -rf /tmp/c && mkdir /tmp/c && gen e 10 1000000000000000 /tmp/c/test.journal
        "$bin/corrupt" /tmp/c/test.journal 1000000005000000 $mode MESSAGE=e-5
        echo "-- no filter:";        "$bin/dump" /tmp/c
        echo "-- filter b.service:"; "$bin/dump" /tmp/c _SYSTEMD_UNIT=b.service
        echo "-- every read call (V8):"; "$bin/v08_damaged" /tmp/c
    done

    echo "== V1 Tail scenarios";              "$bin/v01_tail"
    echo "== V2 Field names";                 "$bin/v02_names"

    echo "== V4 open_directory"
    mkdir -p /tmp/v04/empty /tmp/v04/garbage /tmp/v04/unreadable
    head -c 4096 /dev/urandom > /tmp/v04/garbage/bad.journal
    gen e 3 1000000000000000 /tmp/v04/unreadable/ok.journal
    chmod 700 /tmp/v04/unreadable
    touch /tmp/v04/regular-file
    "$bin/v04_open_dir" "missing path" /tmp/v04/does-not-exist
    "$bin/v04_open_dir" "regular file" /tmp/v04/regular-file
    "$bin/v04_open_dir" "empty folder" /tmp/v04/empty
    "$bin/v04_open_dir" "only a garbage .journal" /tmp/v04/garbage
    "$bin/v04_open_dir" "unreadable, as root" /tmp/v04/unreadable
    chmod 755 "$bin"
    setpriv --reuid=tester --regid=tester --clear-groups "$bin/v04_open_dir" "unreadable, as tester" /tmp/v04/unreadable

    echo "== V5 journald in the container"
    just _start-journald
    mid=$(cat /etc/machine-id)
    echo "sockets: $(cd /run/systemd && ls -d journal* | tr '\n' ' ')"
    "$bin/native_send" /run/systemd/journal/socket 3 MESSAGE=v5-default TEST_ID=v5
    "$bin/native_send" /run/systemd/journal.ns1/socket 3 MESSAGE=v5-ns1 TEST_ID=v5
    sleep 1
    echo "-- default namespace:"; "$bin/v05_count" - system TEST_ID=v5
    echo "-- ns1:";               "$bin/v05_count" ns1 system TEST_ID=v5
    echo "-- rate limit: 20000 entries sent at once"
    "$bin/native_send" /run/systemd/journal/socket 20000 MESSAGE=v5-rate TEST_ID=v5rate
    sleep 2
    "$bin/v05_count" - system TEST_ID=v5rate
    echo "-- rotation of every namespace by SIGUSR2"
    for ns in default ns1 rot1 rot2 rot3; do
        if [ "$ns" = default ]; then
            dir=/var/log/journal/$mid; socket=/run/systemd/journal/socket; open=-
        else
            dir=/var/log/journal/$mid.$ns; socket=/run/systemd/journal.$ns/socket; open=$ns
        fi
        archived() { ls "$dir" | grep -c '^system@.*\.journal$' || true; }
        before=$(archived)
        kill -USR2 "$(cat /run/async-journal-test/$ns.pid)"
        for _ in $(seq 50); do [ "$(archived)" -gt "$before" ] && break; sleep 0.1; done
        after=$(archived)
        "$bin/native_send" "$socket" 2 MESSAGE=v5-after-rotation "TEST_ID=v5rot-$ns" > /dev/null
        sleep 1
        printf '%-8s archived files before %s, after %s; after rotation: ' "$ns" "$before" "$after"
        "$bin/v05_count" "$open" system "TEST_ID=v5rot-$ns"
    done
    echo "-- ownership after systemd-tmpfiles:"
    stat -c '%n %U:%G %a' /var/log/journal /var/log/journal/$mid /var/log/journal/$mid/system.journal
    getfacl -p /var/log/journal/$mid/system.journal 2>/dev/null | grep -v '^#' || echo "(getfacl not installed)"
    echo "-- valgrind:"
    set +e
    valgrind -q --error-exitcode=1 --track-fds=yes /bin/true 2>/dev/null; echo "clean program: exit $?"
    valgrind -q --error-exitcode=1 --track-fds=yes "$bin/fdleak" 2>/tmp/vg.txt; echo "fd left open: exit $?"
    grep -m2 -i "open file descriptor\|FILE DESCRIPTORS" /tmp/vg.txt || true
    echo "-- strace:"
    strace -f -o /dev/null /bin/true; echo "strace exit $?"
    set -e

    echo "== V3 Namespace names"
    "$bin/native_send" /run/systemd/journal/socket 1 MESSAGE=v3-default TEST_ID=v3 > /dev/null
    "$bin/native_send" /run/systemd/journal.ns1/socket 1 MESSAGE=v3-ns1 TEST_ID=v3 > /dev/null
    sleep 1
    "$bin/v03_namespace" TEST_ID=v3

    echo "== V6 Permissions"
    "$bin/native_send" /run/systemd/journal/socket 2 MESSAGE=v6-root TEST_ID=v6root
    setpriv --reuid=tester --regid=tester --clear-groups "$bin/native_send" /run/systemd/journal/socket 2 MESSAGE=v6-tester TEST_ID=v6tester
    sleep 1
    echo "-- journal files: $(ls /var/log/journal/$mid/ | sed -E 's/^system@.*\.journal$/system@<archive>.journal/' | tr '\n' ' ')"
    for groups in --clear-groups --groups=systemd-journal; do
        for flags in system local user; do
            for id in v6root v6tester; do
                printf "%-24s %-6s TEST_ID=%-9s " "$groups" "$flags" "$id"
                setpriv --reuid=tester --regid=tester "$groups" "$bin/v05_count" - "$flags" "TEST_ID=$id"
            done
        done
    done

    echo "== V7 and V18 Journal fd";          "$bin/v07_fd"
    echo "== V9 Seek cursor and boot";        "$bin/v09_seek"
    echo "== V10 Appends by journal-remote";  "$bin/v10_append"
    echo "== V11 Truncated before opening";   "$bin/v11_truncated"
    echo "== V13 Errors after fork";          "$bin/v13_fork"
    echo "== V14 Matches in several batches"; "$bin/v14_matches"
    echo "== V15 Truncated while mapped (3 runs)"
    for _ in 1 2 3; do "$bin/v15_sigbus"; done
    echo "== V16 Journal fd over time";       "$bin/v16_fd"
    echo "== V17 Seek meaning";               "$bin/v17_seek"
    echo "== V20 Monotonic seek resolved to an entry"; "$bin/v20_monotonic"
    echo "== V19 Large values"
    "$bin/v19_large" no
    "$bin/v19_large" yes
    for algo in XZ LZ4 ZSTD; do echo "-- SYSTEMD_JOURNAL_COMPRESS=$algo"; SYSTEMD_JOURNAL_COMPRESS=$algo "$bin/v19_large" yes; done
    echo "== done"

# Inside a container: write COUNT standard entries to OUTPUT through systemd-journal-remote.
# Entry i: MESSAGE=TAG-i, PRIORITY=i%8, _SYSTEMD_UNIT=a.service (even i) or b.service (odd i),
# __REALTIME_TIMESTAMP=FIRST + i*1000000.
_make-journal tag count first output:
    #!/usr/bin/env bash
    set -euo pipefail
    boot=0123456789abcdef0123456789abcdef
    for ((i = 0; i < {{ count }}; i++)); do
        if ((i % 2 == 0)); then unit=a.service; else unit=b.service; fi
        printf '__REALTIME_TIMESTAMP=%d\n' $(({{ first }} + i * 1000000))
        printf '__MONOTONIC_TIMESTAMP=%d\n' $((1000000 + i * 1000000))
        printf '_BOOT_ID=%s\n' "$boot"
        printf 'MESSAGE=%s-%d\n' "{{ tag }}" "$i"
        printf 'PRIORITY=%d\n' $((i % 8))
        printf '_SYSTEMD_UNIT=%s\n' "$unit"
        printf '\n'
    done | /lib/systemd/systemd-journal-remote --compress=no --output="{{ output }}" -

# Inside a container: start journald for the default namespace and for each test
# namespace, without systemd as PID 1 (PLAN.md section 3.2, steps 1 to 3).
_start-journald:
    #!/usr/bin/env bash
    set -euo pipefail
    limit=$(cat /proc/sys/fs/inotify/max_user_instances)
    if [ "$limit" -lt 512 ]; then
        echo "fs.inotify.max_user_instances is $limit; the tests need at least 512." >&2
        echo "Root in the container shares the host's limit. Raise it on the host, for example:" >&2
        echo "  sudo sysctl fs.inotify.max_user_instances=1024" >&2
        exit 1
    fi
    tr -d - < /proc/sys/kernel/random/uuid > /etc/machine-id
    systemd-tmpfiles --create --prefix /var/log/journal
    mkdir -p /run/async-journal-test
    /lib/systemd/systemd-journald > /tmp/journald-default.log 2>&1 &
    echo $! > /run/async-journal-test/default.pid
    for ns in ns1 rot1 rot2 rot3; do
        /lib/systemd/systemd-journald "$ns" > "/tmp/journald-$ns.log" 2>&1 &
        echo $! > "/run/async-journal-test/$ns.pid"
    done
    sockets="/run/systemd/journal/socket /run/systemd/journal.ns1/socket /run/systemd/journal.rot1/socket /run/systemd/journal.rot2/socket /run/systemd/journal.rot3/socket"
    ready=0
    for _ in $(seq 100); do
        missing=0
        for s in $sockets; do [ -S "$s" ] || missing=1; done
        if [ "$missing" = 0 ]; then ready=1; break; fi
        sleep 0.1
    done
    if [ "$ready" = 0 ]; then
        echo "journald sockets did not appear within 10 s:" >&2
        for s in $sockets; do [ -S "$s" ] || echo "  missing $s" >&2; done
        tail -n 20 /tmp/journald-*.log >&2
        exit 1
    fi
    # Without systemd as PID 1, nothing asks the default journald to move from
    # /run/log/journal to persistent storage (systemd-journal-flush.service does that
    # on a real system). SIGUSR1 asks for that flush.
    kill -USR1 "$(cat /run/async-journal-test/default.pid)"
    persistent="/var/log/journal/$(cat /etc/machine-id)/system.journal"
    for _ in $(seq 100); do
        [ -f "$persistent" ] && exit 0
        sleep 0.1
    done
    echo "the default journald did not flush to $persistent within 10 s" >&2
    tail -n 20 /tmp/journald-default.log >&2
    exit 1
