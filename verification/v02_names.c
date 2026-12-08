/* V2: which field names sd_journal_add_match and sd_journal_get_data reject.
 * The fixture's one entry has the fields MESSAGE, X, _X and a 64-character name, so
 * get_data can answer "found" (1), "not found" (-ENOENT) or "rejected" (-EINVAL). */
#include "common.h"

int main(void) {
    char n64[65], n65[66], n300[301], m[512];
    memset(n64, 'L', 64); n64[64] = 0;
    memset(n65, 'L', 65); n65[65] = 0;
    memset(n300, 'L', 300); n300[300] = 0;

    rm_rf("/tmp/v02"); mkdir_p("/tmp/v02");
    FILE *p = jw_open("/tmp/v02/names.journal", "no");
    jw_u64(p, "__REALTIME_TIMESTAMP", FIRST_USEC);
    jw_u64(p, "__MONOTONIC_TIMESTAMP", 1000000);
    jw_text(p, "_BOOT_ID", BOOT_A);
    jw_text(p, "MESSAGE", "names");
    jw_text(p, "X", "1");
    jw_text(p, "_X", "1");
    jw_text(p, n64, "1");
    jw_end_entry(p);
    jw_close(p);

    sd_journal *j;
    int r = sd_journal_open_directory(&j, "/tmp/v02", 0);
    if (r < 0) { printf("open_directory -> %s\n", rv(r)); return 0; }
    r = sd_journal_next(j);
    printf("next -> %s (%s)\n", rv(r), message(j));

    const char *names[] = { "", "X", "_X", "__X", "x", "Xx", "1X", "X1", "A B", "\xc3\x84", "A=B", n64, n65, n300 };
    const char *labels[] = { "empty", "X", "_X", "__X", "x (lowercase)", "Xx (mixed case)", "1X (leading digit)", "X1",
                             "A B (space)", "non-ASCII", "A=B", "64 chars (in entry)", "65 chars", "300 chars" };
    for (unsigned i = 0; i < sizeof names / sizeof *names; i++) {
        snprintf(m, sizeof m, "%s=1", names[i]);
        int rm = sd_journal_add_match(j, m, 0);
        /* flush_matches also drops the current entry, so move back to the entry. */
        sd_journal_flush_matches(j);
        if (sd_journal_seek_head(j) < 0 || sd_journal_next(j) <= 0) { errno = EIO; die("back to the entry"); }
        const void *d; size_t l;
        int rg = sd_journal_get_data(j, names[i], &d, &l);
        printf("%-22s add_match -> %-8s get_data -> %s\n", labels[i], rv(rm), rv(rg));
    }
    sd_journal_close(j);
    return 0;
}
