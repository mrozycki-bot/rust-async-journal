/* V8: every read call on every entry of a damaged journal. Usage: v08_damaged DIR */
#include "common.h"

int main(int argc, char **argv) {
    if (argc != 2) { errno = EINVAL; die("usage: v08_damaged DIR"); }
    sd_journal *j;
    int r = sd_journal_open_directory(&j, argv[1], 0);
    if (r < 0) { printf("open_directory -> %s\n", rv(r)); return 0; }
    for (int calls = 0; calls < 100; calls++) {
        r = sd_journal_next(j);
        if (r == 0) { printf("next -> 0 (end)\n"); break; }
        if (r < 0) { printf("next -> %s\n", rv(r)); continue; }
        uint64_t rt = 0, mono = 0; sd_id128_t boot;
        int r1 = sd_journal_get_realtime_usec(j, &rt);
        int r2 = sd_journal_get_monotonic_usec(j, &mono, &boot);
        char *c = NULL;
        int r3 = sd_journal_get_cursor(j, &c);
        free(c);
        const void *d; size_t l;
        int r4 = sd_journal_get_data(j, "MESSAGE", &d, &l);
        /* PRIORITY is stored after MESSAGE in the entry: on some versions a damaged MESSAGE
           object makes it unreadable too (DESIGN.md 6.4). */
        char prio[64];
        const void *pd; size_t pl;
        int r5 = sd_journal_get_data(j, "PRIORITY", &pd, &pl);
        if (r5 < 0)
            snprintf(prio, sizeof prio, "%s", rv(r5));
        else
            snprintf(prio, sizeof prio, "%d, value %.*s", r5, (int)(pl > 9 ? pl - 9 : 0), (const char *)pd + 9);
        int ok = 0, first_err = 0, er;
        sd_journal_restart_data(j);
        for (int k = 0; k < 100; k++) {
            er = sd_journal_enumerate_data(j, &d, &l);
            if (er == 0) break;
            if (er < 0) { first_err = er; break; }
            ok++;
        }
        /* rv() rotates through four static buffers, so five calls in one printf would
           overwrite the first result with the fifth; the last column is printed apart (so is
           PRIORITY, which is formatted into its own buffer above). */
        char last[32];
        snprintf(last, sizeof last, "%s", first_err ? rv(first_err) : "end");
        printf("entry rt=%llu: realtime %s, monotonic %s, cursor %s, get_data(MESSAGE) %s, get_data(PRIORITY) %s, enumerate_data: %d fields then %s\n",
               (unsigned long long)rt, rv(r1), rv(r2), rv(r3), rv(r4), prio, ok, last);
    }
    sd_journal_close(j);
    return 0;
}
