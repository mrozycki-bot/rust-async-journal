/* Shared helpers for the libsystemd checks in this folder (PLAN.md section 1.1).
 *
 * Every libsystemd return value a check depends on is printed, so a failing call can
 * never look like a normal result. A failure in the check's own setup (writing a
 * fixture, creating a folder) stops the program with exit code 2. */
#ifndef ASYNC_JOURNAL_VERIFY_COMMON_H
#define ASYNC_JOURNAL_VERIFY_COMMON_H

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#include <systemd/sd-journal.h>

#define JOURNAL_REMOTE "/lib/systemd/systemd-journal-remote"
#define FIRST_USEC 1000000000000000ULL
#define BOOT_A "0123456789abcdef0123456789abcdef"
#define BOOT_B "fedcba9876543210fedcba9876543210"

/* errno name, or the number if it is not one the checks expect. */
static inline const char *errname(int e) {
    switch (e) {
    case 0: return "OK";
    case EPERM: return "EPERM";
    case ENOENT: return "ENOENT";
    case EIO: return "EIO";
    case ENXIO: return "ENXIO";
    case E2BIG: return "E2BIG";
    case EBADF: return "EBADF";
    case ECHILD: return "ECHILD";
    case ENOMEM: return "ENOMEM";
    case EACCES: return "EACCES";
    case EBUSY: return "EBUSY";
    case EEXIST: return "EEXIST";
    case ENOTDIR: return "ENOTDIR";
    case EISDIR: return "EISDIR";
    case EINVAL: return "EINVAL";
    case EMFILE: return "EMFILE";
    case EFBIG: return "EFBIG";
    case ENOSPC: return "ENOSPC";
    case ERANGE: return "ERANGE";
    case ENAMETOOLONG: return "ENAMETOOLONG";
    case ENODATA: return "ENODATA";
    case EBADMSG: return "EBADMSG";
    case EPROTONOSUPPORT: return "EPROTONOSUPPORT";
    case EADDRNOTAVAIL: return "EADDRNOTAVAIL";
    case ENOBUFS: return "ENOBUFS";
    case EHOSTDOWN: return "EHOSTDOWN";
    case EUCLEAN: return "EUCLEAN";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    default: {
        static char buf[32];
        snprintf(buf, sizeof buf, "errno %d", e);
        return buf;
    }
    }
}

/* A libsystemd return value as text: "OK", "1", or an errno name. */
static inline const char *rv(int r) {
    static char buf[4][48];
    static int slot;
    char *b = buf[slot++ % 4];
    if (r < 0)
        snprintf(b, sizeof buf[0], "-%s", errname(-r));
    else
        snprintf(b, sizeof buf[0], "%d", r);
    return b;
}

static inline void die(const char *what) {
    fprintf(stderr, "SETUP FAILED: %s: %s\n", what, strerror(errno));
    fflush(stdout);
    exit(2);
}

static inline void mkdir_p(const char *path) {
    char cmd[4096];
    snprintf(cmd, sizeof cmd, "mkdir -p '%s'", path);
    if (system(cmd) != 0)
        die(path);
}

static inline void rm_rf(const char *path) {
    char cmd[4096];
    snprintf(cmd, sizeof cmd, "rm -rf '%s'", path);
    if (system(cmd) != 0)
        die(path);
}

/* ---- Writing fixtures through systemd-journal-remote (export format on stdin). ---- */

/* Opens a writer for one journal file. compress: "no", "yes". */
static inline FILE *jw_open(const char *path, const char *compress) {
    char cmd[4096];
    snprintf(cmd, sizeof cmd, JOURNAL_REMOTE " --compress=%s --output='%s' - >/dev/null 2>&1", compress, path);
    FILE *p = popen(cmd, "w");
    if (!p)
        die("popen systemd-journal-remote");
    return p;
}

static inline void jw_text(FILE *p, const char *name, const char *value) {
    fprintf(p, "%s=%s\n", name, value);
}

static inline void jw_u64(FILE *p, const char *name, unsigned long long v) {
    fprintf(p, "%s=%llu\n", name, v);
}

/* Binary-safe field: NAME\n<le64 length><bytes>\n */
static inline void jw_binary(FILE *p, const char *name, const void *value, uint64_t len) {
    unsigned char le[8];
    for (int k = 0; k < 8; k++)
        le[k] = (unsigned char)(len >> (8 * k));
    fprintf(p, "%s\n", name);
    fwrite(le, 1, 8, p);
    fwrite(value, 1, len, p);
    fputc('\n', p);
}

static inline void jw_end_entry(FILE *p) {
    fputc('\n', p);
}

static inline void jw_close(FILE *p) {
    int st = pclose(p);
    if (st == -1 || !WIFEXITED(st) || WEXITSTATUS(st) != 0) {
        errno = 0;
        die("systemd-journal-remote failed");
    }
}

/* The standard entry used throughout (same as the existing make-journal fixture):
 * MESSAGE=TAG-i, PRIORITY=i%8, _SYSTEMD_UNIT=a.service (even i) / b.service (odd i),
 * BATCH=TAG, realtime first_usec + i s, boot BOOT. The monotonic time moves with the
 * realtime (1 s + (first_usec - FIRST_USEC) + i s), so entries of one boot written in
 * several files keep a consistent order, as in a real journal: libsystemd orders the
 * entries of one boot by their monotonic time. */
static inline void jw_standard_entry(FILE *p, const char *tag, int i, unsigned long long first_usec, const char *boot) {
    char msg[256];
    jw_u64(p, "__REALTIME_TIMESTAMP", first_usec + (unsigned long long)i * 1000000ULL);
    jw_u64(p, "__MONOTONIC_TIMESTAMP", 1000000ULL + (first_usec - FIRST_USEC) + (unsigned long long)i * 1000000ULL);
    jw_text(p, "_BOOT_ID", boot);
    snprintf(msg, sizeof msg, "%s-%d", tag, i);
    jw_text(p, "MESSAGE", msg);
    snprintf(msg, sizeof msg, "%d", i % 8);
    jw_text(p, "PRIORITY", msg);
    jw_text(p, "_SYSTEMD_UNIT", i % 2 == 0 ? "a.service" : "b.service");
    jw_text(p, "BATCH", tag);
    jw_end_entry(p);
}

static inline void make_standard(const char *path, const char *tag, int n, unsigned long long first_usec) {
    FILE *p = jw_open(path, "no");
    for (int i = 0; i < n; i++)
        jw_standard_entry(p, tag, i, first_usec, BOOT_A);
    jw_close(p);
}

/* Writes a standard fixture to a staging folder, then moves it into dir/name, so a
 * reader watching dir sees one complete new file (as a rotation would produce). */
static inline void move_in_standard(const char *dir, const char *name, const char *tag, int n, unsigned long long first_usec) {
    char staged[4096], final[4096];
    mkdir_p("/tmp/verify-staging");
    snprintf(staged, sizeof staged, "/tmp/verify-staging/%s", name);
    snprintf(final, sizeof final, "%s/%s", dir, name);
    unlink(staged);
    make_standard(staged, tag, n, first_usec);
    if (rename(staged, final) < 0)
        die("rename into folder");
}

/* ---- Reading ---- */

/* MESSAGE of the current entry, or a description of why it could not be read. */
static inline const char *message(sd_journal *j) {
    static char buf[512];
    const void *d;
    size_t l;
    int r = sd_journal_get_data(j, "MESSAGE", &d, &l);
    if (r < 0) {
        snprintf(buf, sizeof buf, "<MESSAGE: %s>", rv(r));
        return buf;
    }
    if (l < 8) {
        snprintf(buf, sizeof buf, "<MESSAGE too short>");
        return buf;
    }
    snprintf(buf, sizeof buf, "%.*s", (int)(l - 8), (const char *)d + 8);
    return buf;
}

/* Calls sd_journal_next until it returns 0 (or 1000 calls), printing every entry's
 * MESSAGE and every error. */
static inline void print_rest(sd_journal *j, const char *indent) {
    printf("%snext:", indent);
    int r;
    for (int calls = 0; calls < 1000; calls++) {
        r = sd_journal_next(j);
        if (r == 0) {
            printf(" (end)\n");
            return;
        }
        if (r < 0)
            printf(" [%s]", rv(r));
        else
            printf(" %s", message(j));
    }
    printf(" (stopped after 1000 calls)\n");
}

/* Waits up to ms milliseconds for the journal fd to become readable. */
static inline int wait_fd(int fd, int ms) {
    struct pollfd pfd = { .fd = fd, .events = POLLIN };
    return poll(&pfd, 1, ms);
}

#endif
