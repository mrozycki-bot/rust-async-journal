/* V1: starting at the tail (PLAN.md A2).
 *
 * Each scenario opens a folder, sets up the position the way the scenario says,
 * then moves a new file with 4 entries (BATCH=new, new-0..new-3, units a/b
 * alternating) into the folder and reports which entries come back. The library's
 * goal: exactly the new entries that match the filter, none old, none skipped.
 *
 * Orders:
 *   original: seek_tail, previous, then add_match   (the design before A2)
 *   a2:       seek_tail, add_match, previous        (A2: previous on first poll)
 * fallback: if previous returns 0, seek_head (A2). */
#include "common.h"

static void scenario(const char *title, int populated, const char *match, int a2_order, int fallback) {
    const char *dir = "/tmp/v01";
    rm_rf(dir);
    mkdir_p(dir);
    if (populated)
        make_standard("/tmp/v01/old.journal", "old", 6, FIRST_USEC);

    printf("-- %s\n", title);
    sd_journal *j;
    int r = sd_journal_open_directory(&j, dir, 0);
    if (r < 0) {
        printf("   open_directory -> %s\n", rv(r));
        return;
    }
    int fd = sd_journal_get_fd(j);
    printf("   get_fd -> %s\n", rv(fd));

    r = sd_journal_seek_tail(j);
    printf("   seek_tail -> %s\n", rv(r));
    if (match && a2_order) {
        r = sd_journal_add_match(j, match, 0);
        printf("   add_match(%s) -> %s\n", match, rv(r));
    }
    r = sd_journal_previous(j);
    printf("   previous -> %s%s%s\n", rv(r), r > 0 ? ", at " : "", r > 0 ? message(j) : "");
    if (r == 0 && fallback) {
        int r2 = sd_journal_seek_head(j);
        printf("   seek_head (fallback) -> %s\n", rv(r2));
    }
    if (match && !a2_order) {
        r = sd_journal_add_match(j, match, 0);
        printf("   add_match(%s) -> %s\n", match, rv(r));
    }
    print_rest(j, "   before new file, ");

    move_in_standard(dir, "new.journal", "new", 4, FIRST_USEC + 100000000ULL);
    r = wait_fd(fd, 5000);
    printf("   fd readable after new file -> %d\n", r);
    r = sd_journal_process(j);
    printf("   process -> %s\n", rv(r));
    print_rest(j, "   after new file, ");
    sd_journal_close(j);
}

int main(void) {
    scenario("1 entries exist, no filter, a2 order, fallback", 1, NULL, 1, 1);
    scenario("2 entries exist, filter b.service, ORIGINAL order", 1, "_SYSTEMD_UNIT=b.service", 0, 0);
    scenario("3 entries exist, filter b.service, a2 order, fallback", 1, "_SYSTEMD_UNIT=b.service", 1, 1);
    scenario("4 empty folder, no filter, a2 order, NO fallback", 0, NULL, 1, 0);
    scenario("5 empty folder, no filter, a2 order, fallback", 0, NULL, 1, 1);
    scenario("6 filter matching nothing yet (BATCH=new), a2 order, NO fallback", 1, "BATCH=new", 1, 0);
    scenario("7 filter matching nothing yet (BATCH=new), a2 order, fallback", 1, "BATCH=new", 1, 1);
    return 0;
}
