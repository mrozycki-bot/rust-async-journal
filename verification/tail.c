/* Usage: tail DIR [FIELD=VALUE]
 * Checks the portable way to start after the last entry: seek_tail, then previous,
 * then next. Prints where previous() landed and what next() returns. */
#include <stdio.h>
#include <string.h>
#include <systemd/sd-journal.h>

int main(int argc, char **argv) {
    sd_journal *j;
    int r = sd_journal_open_directory(&j, argv[1], 0);
    if (r < 0) { printf("open: %s\n", strerror(-r)); return 1; }
    if (argc > 2 && (r = sd_journal_add_match(j, argv[2], 0)) < 0) { printf("add_match: %s\n", strerror(-r)); return 1; }
    if ((r = sd_journal_seek_tail(j)) < 0) { printf("seek_tail: %s\n", strerror(-r)); return 1; }
    r = sd_journal_previous(j);
    const void *d; size_t l;
    int rd;
    if (r > 0 && (rd = sd_journal_get_data(j, "MESSAGE", &d, &l)) >= 0)
        printf("previous -> %d, at %.*s; ", r, (int)l, (const char *)d);
    else if (r > 0)
        printf("previous -> %d, MESSAGE: %s; ", r, strerror(-rd));
    else
        printf("previous -> %d; ", r);
    printf("next -> %d\n", sd_journal_next(j));
    sd_journal_close(j);
    return 0;
}
