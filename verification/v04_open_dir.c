/* V4: sd_journal_open_directory on unusual paths. Usage: v04_open_dir LABEL PATH */
#include "common.h"

int main(int argc, char **argv) {
    if (argc != 3) { errno = EINVAL; die("usage: v04_open_dir LABEL PATH"); }
    sd_journal *j;
    int r = sd_journal_open_directory(&j, argv[2], 0);
    if (r < 0) { printf("%-28s open -> %s\n", argv[1], rv(r)); return 0; }
    int fd = sd_journal_get_fd(j);
    int n = 0, e = 0;
    for (int calls = 0; calls < 100000; calls++) {
        int k = sd_journal_next(j);
        if (k == 0) break;
        if (k < 0) e++; else n++;
    }
    printf("%-28s open -> %s, get_fd -> %s, entries %d, next errors %d\n", argv[1], rv(r), rv(fd), n, e);
    sd_journal_close(j);
    return 0;
}
