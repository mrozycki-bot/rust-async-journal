/* Usage: seek_filter DIR
 * For each seek kind, runs the same query twice: seek then add_match, and
 * add_match then seek. Prints the MESSAGE of every entry returned.
 * Fixture: make-journal.sh with 10 entries; odd entries are b.service. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <systemd/sd-journal.h>

#define FIRST 1000000000000000ULL
#define MATCH "_SYSTEMD_UNIT=b.service"

static char *cursor_of_entry3(const char *dir) {
    sd_journal *j; char *c = NULL;
    int r = sd_journal_open_directory(&j, dir, 0);
    if (r < 0) { printf("open: %s\n", strerror(-r)); exit(1); }
    for (int i = 0; i <= 3; i++)
        if ((r = sd_journal_next(j)) <= 0) { printf("next: %d\n", r); exit(1); }
    if ((r = sd_journal_get_cursor(j, &c)) < 0) { printf("get_cursor: %s\n", strerror(-r)); exit(1); }
    sd_journal_close(j);
    return c;
}

static int do_seek(sd_journal *j, const char *kind, const char *cursor) {
    sd_id128_t boot;
    if (sd_id128_from_string("0123456789abcdef0123456789abcdef", &boot) < 0) abort();
    if (!strcmp(kind, "head")) return sd_journal_seek_head(j);
    if (!strcmp(kind, "tail")) return sd_journal_seek_tail(j);
    if (!strcmp(kind, "realtime")) return sd_journal_seek_realtime_usec(j, FIRST + 3000000);   /* entry 3 */
    if (!strcmp(kind, "monotonic")) return sd_journal_seek_monotonic_usec(j, boot, 4000000);   /* entry 3 */
    if (!strcmp(kind, "cursor")) return sd_journal_seek_cursor(j, cursor);                     /* entry 3 */
    abort();
}

static void run(const char *dir, const char *kind, const char *cursor, int filter_first) {
    sd_journal *j;
    int r0 = sd_journal_open_directory(&j, dir, 0);
    if (r0 < 0) { printf("open: %s\n", strerror(-r0)); exit(1); }
    int r1, r2;
    if (filter_first) { r1 = sd_journal_add_match(j, MATCH, 0); r2 = do_seek(j, kind, cursor); }
    else              { r1 = do_seek(j, kind, cursor); r2 = sd_journal_add_match(j, MATCH, 0); }
    printf("%-9s %-17s:", kind, filter_first ? "filter, then seek" : "seek, then filter");
    if (r1 < 0 || r2 < 0) printf(" setup error %d %d", r1, r2);
    int r;
    while ((r = sd_journal_next(j)) > 0) {
        const void *d; size_t l;
        int rd = sd_journal_get_data(j, "MESSAGE", &d, &l);
        if (rd < 0) printf(" <MESSAGE: %s>", strerror(-rd));
        else printf(" %.*s", (int)l - 8, (const char *)d + 8);
    }
    if (r < 0) printf(" next error: %s", strerror(-r));
    printf("\n");
    sd_journal_close(j);
}

int main(int argc, char **argv) {
    if (argc != 2) { printf("usage: seek_filter DIR\n"); return 1; }
    char *cursor = cursor_of_entry3(argv[1]);
    const char *kinds[] = { "head", "tail", "realtime", "monotonic", "cursor" };
    for (int k = 0; k < 5; k++) {
        run(argv[1], kinds[k], cursor, 0);
        run(argv[1], kinds[k], cursor, 1);
    }
    free(cursor);
    return 0;
}
