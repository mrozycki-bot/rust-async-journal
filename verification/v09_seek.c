/* V9: seek_cursor with a malformed cursor and with a cursor from another journal;
 * seek_monotonic_usec with an unknown boot ID. */
#include "common.h"

int main(void) {
    rm_rf("/tmp/v09"); mkdir_p("/tmp/v09/a"); mkdir_p("/tmp/v09/b");
    make_standard("/tmp/v09/a/a.journal", "a", 10, FIRST_USEC);
    make_standard("/tmp/v09/b/b.journal", "b", 10, FIRST_USEC + 500000ULL);  /* between a's entries */
    sd_journal *j;
    char *other = NULL;
    if (sd_journal_open_directory(&j, "/tmp/v09/b", 0) < 0) die("open b");
    for (int i = 0; i <= 3; i++) sd_journal_next(j);
    int r = sd_journal_get_cursor(j, &other);
    printf("cursor of b-3 -> %s\n", rv(r));
    sd_journal_close(j);

    const char *cursors[] = { "garbage", "", "s=;i=;b=;m=;t=;x=", other };
    const char *labels[] = { "\"garbage\"", "\"\"", "fields all empty", "cursor of b-3 (other journal)" };
    for (int k = 0; k < 4; k++) {
        if (sd_journal_open_directory(&j, "/tmp/v09/a", 0) < 0) die("open a");
        r = sd_journal_seek_cursor(j, cursors[k]);
        printf("-- seek_cursor(%s) -> %s; ", labels[k], rv(r));
        print_rest(j, "");
        sd_journal_close(j);
    }
    free(other);

    sd_id128_t unknown;
    sd_id128_from_string("00000000000000000000000000000001", &unknown);
    if (sd_journal_open_directory(&j, "/tmp/v09/a", 0) < 0) die("open a");
    r = sd_journal_seek_monotonic_usec(j, unknown, 4000000);
    printf("-- seek_monotonic_usec(unknown boot, 4 s) -> %s; ", rv(r));
    print_rest(j, "");
    sd_journal_close(j);
    return 0;
}
