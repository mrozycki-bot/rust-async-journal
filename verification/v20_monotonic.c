/* V20: a version-independent SeekTo::Monotonic, resolved to an exact entry at stream
 * start, using only behaviour that 6.12 found the same on 245, 255 and 261.
 *
 * 1. Only the match _BOOT_ID=<boot>; seek_monotonic_usec(boot, usec); read forward,
 *    skipping entries with monotonic < usec. The first other entry is the target.
 * 2. None left in the boot: with the boot match still set, seek_tail + previous gives the
 *    boot's last entry; the target is just after it.
 * 3. No entry in the boot at all: reported as "boot has no entries".
 * 4. Flush the match, add the caller's filters, seek_cursor(target). When the target is
 *    "just after" the boot's last entry, that entry itself must not be returned:
 *      proposal:  one unconditional next() to skip it;
 *      corrected: skip the first entry only if it IS that entry (sd_journal_test_cursor),
 *                 because with a caller filter that excludes it, next() lands on the first
 *                 matching entry after it, and an unconditional skip would lose that one.
 *
 * Fixture (as V17): boot A, A-0..A-4 (realtime +0..4 s, monotonic 1..5 s);
 * boot B, B-0..B-4 (realtime +100..104 s, monotonic 1..5 s). */
#include "common.h"

#define BOOT_UNKNOWN "00000000000000000000000000000001"

static sd_journal *open_fixture(void) {
    sd_journal *j;
    if (sd_journal_open_directory(&j, "/tmp/v20", 0) < 0) die("open");
    return j;
}

static void add_caller_filter(sd_journal *j, const char **filter) {
    for (; filter && *filter; filter++) {
        int r = sd_journal_add_match(j, *filter, 0);
        if (r < 0) printf(" [add_match(%s) -> %s]", *filter, rv(r));
    }
}

/* Runs the whole sequence; corrected selects the step-4 variant. */
static void run(const char *boot_hex, unsigned long long usec, const char **filter, int corrected) {
    sd_id128_t boot;
    if (sd_id128_from_string(boot_hex, &boot) < 0) die("boot id");
    sd_journal *j = open_fixture();
    char match[64];
    snprintf(match, sizeof match, "_BOOT_ID=%s", boot_hex);

    /* Step 1. */
    int r = sd_journal_add_match(j, match, 0);
    if (r < 0) { printf(" add_match(boot) -> %s\n", rv(r)); sd_journal_close(j); return; }
    r = sd_journal_seek_monotonic_usec(j, boot, usec);
    if (r < 0) { printf(" seek_monotonic -> %s\n", rv(r)); sd_journal_close(j); return; }
    char *target = NULL;
    int after = 0;
    for (int calls = 0; calls < 1000; calls++) {
        r = sd_journal_next(j);
        if (r < 0) { printf(" next -> %s\n", rv(r)); sd_journal_close(j); return; }
        if (r == 0) break;
        uint64_t m; sd_id128_t b;
        r = sd_journal_get_monotonic_usec(j, &m, &b);
        if (r < 0) { printf(" get_monotonic -> %s\n", rv(r)); sd_journal_close(j); return; }
        if (!sd_id128_equal(b, boot)) { printf(" UNEXPECTED: entry from another boot despite the match\n"); sd_journal_close(j); return; }
        if (m >= usec) {
            if (sd_journal_get_cursor(j, &target) < 0) die("cursor");
            printf(" target=%s;", message(j));
            break;
        }
    }
    /* Step 2. */
    if (!target) {
        r = sd_journal_seek_tail(j);
        int rp = sd_journal_previous(j);
        if (r < 0 || rp < 0) { printf(" seek_tail -> %s, previous -> %s\n", rv(r), rv(rp)); sd_journal_close(j); return; }
        if (rp == 0) {
            /* Step 3. */
            printf(" boot has no entries\n");
            sd_journal_close(j);
            return;
        }
        if (sd_journal_get_cursor(j, &target) < 0) die("cursor");
        after = 1;
        printf(" target=after %s;", message(j));
    }
    /* Step 4. */
    sd_journal_flush_matches(j);
    add_caller_filter(j, filter);
    r = sd_journal_seek_cursor(j, target);
    if (r < 0) { printf(" seek_cursor -> %s\n", rv(r)); free(target); sd_journal_close(j); return; }
    printf(" next:");
    int first = 1;
    for (int calls = 0; calls < 1000; calls++) {
        r = sd_journal_next(j);
        if (r == 0) break;
        if (r < 0) { printf(" [%s]", rv(r)); continue; }
        if (first && after) {
            first = 0;
            if (!corrected) continue;                      /* proposal: always skip */
            int t = sd_journal_test_cursor(j, target);
            if (t > 0) continue;                           /* it is the boot's last entry */
            if (t < 0) printf(" [test_cursor -> %s]", rv(t));
        }
        first = 0;
        printf(" %s", message(j));
    }
    printf(" (end)\n");
    free(target);
    sd_journal_close(j);
}

int main(void) {
    rm_rf("/tmp/v20"); mkdir_p("/tmp/v20");
    FILE *p = jw_open("/tmp/v20/two-boots.journal", "no");
    for (int k = 0; k < 2; k++)
        for (int i = 0; i < 5; i++) {
            char msg[32];
            jw_u64(p, "__REALTIME_TIMESTAMP", FIRST_USEC + (k ? 100000000ULL : 0) + (unsigned long long)i * 1000000ULL);
            jw_u64(p, "__MONOTONIC_TIMESTAMP", 1000000ULL + (unsigned long long)i * 1000000ULL);
            jw_text(p, "_BOOT_ID", k ? BOOT_B : BOOT_A);
            snprintf(msg, sizeof msg, "%s-%d", k ? "B" : "A", i);
            jw_text(p, "MESSAGE", msg);
            jw_end_entry(p);
        }
    jw_close(p);

    const char *only_b1[] = { "MESSAGE=B-1", NULL };
    const char *a4_or_b1[] = { "MESSAGE=A-4", "MESSAGE=B-1", NULL };
    struct {
        const char *label, *boot; unsigned long long usec; const char **filter; const char *expect;
    } cases[] = {
        { "A, 3.5 s", BOOT_A, 3500000ULL, NULL, "A-3 A-4 B-0 B-1 B-2 B-3 B-4" },
        { "B, 0 s", BOOT_B, 0, NULL, "B-0 B-1 B-2 B-3 B-4" },
        { "B, 2 s", BOOT_B, 2000000ULL, NULL, "B-1 B-2 B-3 B-4" },
        { "A, 9 s (past A's last)", BOOT_A, 9000000ULL, NULL, "B-0 B-1 B-2 B-3 B-4" },
        { "unknown boot", BOOT_UNKNOWN, 4000000ULL, NULL, "boot has no entries" },
        { "B, 9 s (past B's last)", BOOT_B, 9000000ULL, NULL, "(nothing)" },
        { "A, 3.5 s, filter A-4|B-1", BOOT_A, 3500000ULL, a4_or_b1, "A-4 B-1" },
        { "A, 9 s, filter B-1", BOOT_A, 9000000ULL, only_b1, "B-1" },
        { "A, 9 s, filter A-4|B-1", BOOT_A, 9000000ULL, a4_or_b1, "B-1" },
    };
    for (int corrected = 0; corrected <= 1; corrected++) {
        printf("-- step 4 as %s\n", corrected ? "corrected (skip only if it is the target)" : "proposed (unconditional skip)");
        for (unsigned k = 0; k < sizeof cases / sizeof *cases; k++) {
            printf("   %-28s expect %-30s got:", cases[k].label, cases[k].expect);
            run(cases[k].boot, cases[k].usec, cases[k].filter, corrected);
        }
    }
    return 0;
}
