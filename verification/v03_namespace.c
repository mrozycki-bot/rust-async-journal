/* V3: sd_journal_open_namespace with odd namespace names, and how many entries with
 * the given match each opened journal returns (the match keeps journald's own log
 * messages out of the count). Run while journald instances for the default namespace
 * and ns1 are running (just _start-journald). Usage: v03_namespace MATCH */
#include "common.h"

static const char *match;

static void try(const char *label, const char *ns, int flags) {
    sd_journal *j;
    int r = sd_journal_open_namespace(&j, ns, flags);
    if (r < 0) { printf("%-34s open -> %s\n", label, rv(r)); return; }
    int rm = sd_journal_add_match(j, match, 0);
    if (rm < 0) { printf("%-34s add_match -> %s\n", label, rv(rm)); sd_journal_close(j); return; }
    int n = 0, e = 0;
    for (int calls = 0; calls < 200000; calls++) {
        int k = sd_journal_next(j);
        if (k == 0) break;
        if (k < 0) e++; else n++;
    }
    printf("%-34s open -> %s, entries %d, next errors %d\n", label, rv(r), n, e);
    sd_journal_close(j);
}

int main(int argc, char **argv) {
    if (argc != 2) { errno = EINVAL; die("usage: v03_namespace MATCH"); }
    match = argv[1];
    char longname[301];
    memset(longname, 'n', 300); longname[300] = 0;
    int base = SD_JOURNAL_LOCAL_ONLY | SD_JOURNAL_SYSTEM;
    try("NULL (default)", NULL, base);
    try("\"ns1\"", "ns1", base);
    try("\"ns1\" + INCLUDE_DEFAULT", "ns1", base | SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE);
    try("NULL + ALL_NAMESPACES", NULL, base | SD_JOURNAL_ALL_NAMESPACES);
    try("\"\" (empty)", "", base);
    try("\"doesnotexist\"", "doesnotexist", base);
    try("\"..\"", "..", base);
    try("\"a/b\"", "a/b", base);
    try("300 chars", longname, base);
    return 0;
}
