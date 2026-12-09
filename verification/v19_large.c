/* V19: large field values. Writes one entry per size with a field BIG whose
 * NAME=value data is that many bytes, and reads each entry with libsystemd's default
 * data threshold and with threshold 0.
 * Usage: v19_large no|yes            write to /tmp/v19 and read it back
 *        v19_large write yes DIR     only write DIR/large.journal
 *        v19_large read DIR          only read DIR (a file written elsewhere)
 * With yes, the algorithm is the build's default, or SYSTEMD_JOURNAL_COMPRESS. */
#include "common.h"

static unsigned char pattern(size_t i) {
    return (unsigned char)('a' + (i * 7 + i / 1000) % 26);
}

static const size_t payloads[] = { 1024, 65535, 65536, 65537, 102400, 1048576 };
static const int n = sizeof payloads / sizeof *payloads;

static void write_file(const char *dir, const char *compress) {
    char path[4096];
    rm_rf(dir); mkdir_p(dir);
    snprintf(path, sizeof path, "%s/large.journal", dir);
    FILE *p = jw_open(path, compress);
    unsigned char *buf = malloc(1048576);
    if (!buf) die("malloc");
    for (int k = 0; k < n; k++) {
        size_t vlen = payloads[k] - 4;   /* "BIG=" */
        for (size_t i = 0; i < vlen; i++) buf[i] = pattern(i);
        char msg[32];
        jw_u64(p, "__REALTIME_TIMESTAMP", FIRST_USEC + (unsigned long long)k * 1000000ULL);
        jw_u64(p, "__MONOTONIC_TIMESTAMP", 1000000ULL + (unsigned long long)k * 1000000ULL);
        jw_text(p, "_BOOT_ID", BOOT_A);
        snprintf(msg, sizeof msg, "size-%zu", payloads[k]);
        jw_text(p, "MESSAGE", msg);
        jw_binary(p, "BIG", buf, vlen);
        jw_end_entry(p);
    }
    jw_close(p);
    free(buf);
}

static void read_dir(const char *dir) {
    char path[4096];
    snprintf(path, sizeof path, "%s/large.journal", dir);
    /* Which compression the file uses: header incompatible_flags at offset 12. */
    FILE *f = fopen(path, "rb");
    unsigned char h[16];
    if (!f || fread(h, 1, 16, f) != 16) die("read header");
    fclose(f);
    unsigned flags = h[12] | h[13] << 8 | h[14] << 16 | (unsigned)h[15] << 24;
    printf("file flags:%s%s%s%s\n", flags & 1 ? " XZ" : "", flags & 2 ? " LZ4" : "", flags & 8 ? " ZSTD" : "",
           flags & 16 ? " COMPACT" : "");

    sd_journal *j;
    int ro = sd_journal_open_directory(&j, dir, 0);
    if (ro < 0) { printf("open_directory -> %s\n", rv(ro)); return; }
    size_t def = 0;
    int r = sd_journal_get_data_threshold(j, &def);
    printf("get_data_threshold -> %s, default %zu\n", rv(r), def);
    for (int k = 0; k < n; k++) {
        int rn = sd_journal_next(j);
        if (rn <= 0) { printf("next -> %s (expected entry %d)\n", rv(rn), k); break; }
        const void *d; size_t l;
        int r1 = sd_journal_get_data(j, "BIG", &d, &l);
        int prefix_ok = 1;
        for (size_t i = 4; r1 >= 0 && i < l; i++)
            if (((const unsigned char *)d)[i] != pattern(i - 4)) { prefix_ok = 0; break; }
        size_t l_default = r1 >= 0 ? l : 0;
        /* enumerate_data with the default threshold */
        size_t l_enum = 0;
        sd_journal_restart_data(j);
        while (sd_journal_enumerate_data(j, &d, &l) > 0)
            if (l >= 4 && !memcmp(d, "BIG=", 4)) l_enum = l;
        sd_journal_set_data_threshold(j, 0);
        int r2 = sd_journal_get_data(j, "BIG", &d, &l);
        int whole_ok = r2 >= 0 && l == payloads[k];
        for (size_t i = 4; whole_ok && i < l; i++)
            if (((const unsigned char *)d)[i] != pattern(i - 4)) whole_ok = 0;
        sd_journal_set_data_threshold(j, def);
        printf("data %7zu: default -> %s, %7zu bytes%s%s, enumerate %7zu; threshold 0 -> %s, %7zu bytes%s\n",
               payloads[k], rv(r1), l_default, l_default < payloads[k] ? " CUT" : "      ",
               prefix_ok ? "" : " (NOT a prefix!)", l_enum, rv(r2), l, whole_ok ? " whole" : " NOT WHOLE");
    }
    sd_journal_close(j);
}

int main(int argc, char **argv) {
    if (argc == 2 && (!strcmp(argv[1], "no") || !strcmp(argv[1], "yes"))) {
        printf("compress=%s, ", argv[1]);
        write_file("/tmp/v19", argv[1]);
        read_dir("/tmp/v19");
    } else if (argc == 4 && !strcmp(argv[1], "write")) {
        write_file(argv[3], argv[2]);
        printf("wrote %s/large.journal\n", argv[3]);
    } else if (argc == 3 && !strcmp(argv[1], "read")) {
        read_dir(argv[2]);
    } else {
        errno = EINVAL;
        die("usage: v19_large no|yes | write no|yes DIR | read DIR");
    }
    return 0;
}
