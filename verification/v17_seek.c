/* V17: seek meaning. Fixture: boot A entries A-0..A-4 (realtime F+0..4 s, monotonic
 * 1..5 s), boot B entries B-0..B-4 (realtime F+100..104 s, monotonic 1..5 s). */
#include "common.h"

static sd_journal *open_fixture(void) {
    sd_journal *j;
    if (sd_journal_open_directory(&j, "/tmp/v17", 0) < 0) die("open");
    return j;
}

int main(void) {
    rm_rf("/tmp/v17"); mkdir_p("/tmp/v17");
    FILE *p = jw_open("/tmp/v17/two-boots.journal", "no");
    for (int i = 0; i < 5; i++) {
        char msg[32];
        jw_u64(p, "__REALTIME_TIMESTAMP", FIRST_USEC + (unsigned long long)i * 1000000ULL);
        jw_u64(p, "__MONOTONIC_TIMESTAMP", 1000000ULL + (unsigned long long)i * 1000000ULL);
        jw_text(p, "_BOOT_ID", BOOT_A);
        snprintf(msg, sizeof msg, "A-%d", i);
        jw_text(p, "MESSAGE", msg);
        jw_end_entry(p);
    }
    for (int i = 0; i < 5; i++) {
        char msg[32];
        jw_u64(p, "__REALTIME_TIMESTAMP", FIRST_USEC + 100000000ULL + (unsigned long long)i * 1000000ULL);
        jw_u64(p, "__MONOTONIC_TIMESTAMP", 1000000ULL + (unsigned long long)i * 1000000ULL);
        jw_text(p, "_BOOT_ID", BOOT_B);
        snprintf(msg, sizeof msg, "B-%d", i);
        jw_text(p, "MESSAGE", msg);
        jw_end_entry(p);
    }
    jw_close(p);

    sd_journal *j = open_fixture();
    print_rest(j, "-- fresh handle, no seek: ");
    sd_journal_close(j);

    struct { const char *label; unsigned long long t; } rt[] = {
        { "exact A-2", FIRST_USEC + 2000000ULL },
        { "between A-2 and A-3", FIRST_USEC + 2500000ULL },
        { "before the first", FIRST_USEC - 1000000ULL },
        { "between A-4 and B-0", FIRST_USEC + 50000000ULL },
        { "after the last", FIRST_USEC + 200000000ULL },
    };
    for (unsigned k = 0; k < sizeof rt / sizeof *rt; k++) {
        j = open_fixture();
        int r = sd_journal_seek_realtime_usec(j, rt[k].t);
        printf("-- seek_realtime(%s) -> %s; ", rt[k].label, rv(r));
        print_rest(j, "");
        sd_journal_close(j);
    }

    sd_id128_t a, b;
    sd_id128_from_string(BOOT_A, &a);
    sd_id128_from_string(BOOT_B, &b);
    struct { const char *label; sd_id128_t boot; unsigned long long t; } mono[] = {
        { "boot A, 3.5 s", a, 3500000ULL },
        { "boot A, after its last entry (9 s)", a, 9000000ULL },
        { "boot B, 0 s", b, 0 },
        { "boot B, 2 s", b, 2000000ULL },
    };
    for (unsigned k = 0; k < sizeof mono / sizeof *mono; k++) {
        j = open_fixture();
        int r = sd_journal_seek_monotonic_usec(j, mono[k].boot, mono[k].t);
        printf("-- seek_monotonic(%s) -> %s; ", mono[k].label, rv(r));
        print_rest(j, "");
        sd_journal_close(j);
    }
    return 0;
}
