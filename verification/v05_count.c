/* Counts entries in a namespace that match the given FIELD=value matches.
 * Usage: v05_count NAMESPACE|- FLAGS MATCH...   (FLAGS: system, all, none, user)
 * Used by V5 (journald harness) and V6 (permissions). */
#include "common.h"

int main(int argc, char **argv) {
    if (argc < 3) { errno = EINVAL; die("usage: v05_count NAMESPACE|- FLAGS MATCH..."); }
    const char *ns = strcmp(argv[1], "-") ? argv[1] : NULL;
    int flags = 0;
    if (!strcmp(argv[2], "system")) flags = SD_JOURNAL_LOCAL_ONLY | SD_JOURNAL_SYSTEM;
    else if (!strcmp(argv[2], "user")) flags = SD_JOURNAL_LOCAL_ONLY | SD_JOURNAL_CURRENT_USER;
    else if (!strcmp(argv[2], "local")) flags = SD_JOURNAL_LOCAL_ONLY;
    else if (strcmp(argv[2], "none")) { errno = EINVAL; die("flags"); }
    sd_journal *j;
    int r = sd_journal_open_namespace(&j, ns, flags);
    if (r < 0) { printf("open(%s, %s) -> %s\n", argv[1], argv[2], rv(r)); return 0; }
    for (int a = 3; a < argc; a++) {
        int m = sd_journal_add_match(j, argv[a], 0);
        if (m < 0) printf("add_match(%s) -> %s\n", argv[a], rv(m));
    }
    long n = 0, e = 0;
    for (long calls = 0; calls < 1000000; calls++) {
        int k = sd_journal_next(j);
        if (k == 0) break;
        if (k < 0) e++; else n++;
    }
    printf("open(%s, %s) -> %s, matching entries %ld, next errors %ld\n", argv[1], argv[2], rv(r), n, e);
    sd_journal_close(j);
    return 0;
}
