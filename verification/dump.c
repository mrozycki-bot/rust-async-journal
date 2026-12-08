/* Usage: dump DIR [FIELD=VALUE]
 * Opens DIR with sd_journal_open_directory(DIR, 0), optionally adds one match,
 * and prints every entry's MESSAGE and realtime timestamp, plus every error. */
#include <stdio.h>
#include <string.h>
#include <systemd/sd-journal.h>

int main(int argc, char **argv) {
    sd_journal *j;
    int r = sd_journal_open_directory(&j, argv[1], 0);
    if (r < 0) { printf("open: %s\n", strerror(-r)); return 1; }
    if (argc > 2) {
        r = sd_journal_add_match(j, argv[2], 0);
        if (r < 0) { printf("add_match: %s\n", strerror(-r)); return 1; }
    }
    /* Keep calling sd_journal_next() after an error, to see whether it moves on.
     * Capped at 50 calls so a stuck read position shows up as repeated errors. */
    for (int calls = 0; calls < 50; calls++) {
        r = sd_journal_next(j);
        if (r == 0) { printf("next -> 0 (end)\n"); break; }
        if (r < 0) { printf("next -> %s\n", strerror(-r)); continue; }
        const void *d; size_t l; uint64_t t = 0;
        int rt = sd_journal_get_realtime_usec(j, &t);
        if (rt < 0) printf("realtime error: %s; ", strerror(-rt));
        r = sd_journal_get_data(j, "MESSAGE", &d, &l);
        if (r < 0) printf("entry t=%llu MESSAGE error: %s\n", (unsigned long long)t, strerror(-r));
        else printf("entry t=%llu %.*s\n", (unsigned long long)t, (int)l, (const char *)d);
    }
    sd_journal_close(j);
    return 0;
}
