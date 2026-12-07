/* Usage: tail DIR [FIELD=VALUE]
 * Checks the portable way to start after the last entry: seek_tail, then previous,
 * then next. Prints where previous() landed and what next() returns. */
#include <stdio.h>
#include <string.h>
#include <systemd/sd-journal.h>

int main(int argc, char **argv) {
    sd_journal *j;
    sd_journal_open_directory(&j, argv[1], 0);
    if (argc > 2) sd_journal_add_match(j, argv[2], 0);
    sd_journal_seek_tail(j);
    int r = sd_journal_previous(j);
    const void *d; size_t l;
    if (r > 0 && sd_journal_get_data(j, "MESSAGE", &d, &l) >= 0)
        printf("previous -> %d, at %.*s; ", r, (int)l, (const char *)d);
    else
        printf("previous -> %d; ", r);
    printf("next -> %d\n", sd_journal_next(j));
    sd_journal_close(j);
    return 0;
}
