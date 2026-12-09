/* V14: matches added in separate batches (what several add_filter calls do) combine
 * like one batch: same field OR, different fields AND. Standard fixture of 16 entries:
 * unit a for even i, b for odd i; PRIORITY = i % 8. */
#include "common.h"

static void run(const char *label, const char **matches, int n) {
    sd_journal *j;
    if (sd_journal_open_directory(&j, "/tmp/v14", 0) < 0) die("open");
    printf("-- %s:", label);
    for (int k = 0; k < n; k++) {
        int r = sd_journal_add_match(j, matches[k], 0);
        if (r < 0) printf(" [add_match(%s) -> %s]", matches[k], rv(r));
    }
    printf("\n");
    print_rest(j, "   ");
    sd_journal_close(j);
}

int main(void) {
    rm_rf("/tmp/v14"); mkdir_p("/tmp/v14");
    make_standard("/tmp/v14/a.journal", "e", 16, FIRST_USEC);
    const char *one[] = { "_SYSTEMD_UNIT=a.service", "_SYSTEMD_UNIT=b.service", "PRIORITY=3" };
    const char *interleaved[] = { "_SYSTEMD_UNIT=a.service", "PRIORITY=3", "_SYSTEMD_UNIT=b.service" };
    const char *two_prio[] = { "PRIORITY=3", "_SYSTEMD_UNIT=a.service", "PRIORITY=2" };
    run("a, b, PRIORITY=3 (expect e-3 e-11)", one, 3);
    run("a, PRIORITY=3, b (interleaved; expect e-3 e-11)", interleaved, 3);
    run("PRIORITY=3, a, PRIORITY=2 (expect e-2 e-10)", two_prio, 3);
    return 0;
}
