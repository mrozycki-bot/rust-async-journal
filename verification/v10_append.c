/* V10: entries appended to an existing file by a running systemd-journal-remote
 * (stdin kept open): is an inotify-based reader of the folder woken, and does it
 * see the new entry? */
#include "common.h"

int main(void) {
    rm_rf("/tmp/v10"); mkdir_p("/tmp/v10");
    FILE *p = jw_open("/tmp/v10/live.journal", "no");
    jw_standard_entry(p, "live", 0, FIRST_USEC, BOOT_A);
    fflush(p);
    sleep(1);
    sd_journal *j;
    int r = sd_journal_open_directory(&j, "/tmp/v10", 0);
    printf("open_directory -> %s\n", rv(r));
    if (r < 0) return 0;
    int fd = sd_journal_get_fd(j);
    printf("get_fd -> %s\n", rv(fd));
    print_rest(j, "before append, ");
    jw_standard_entry(p, "live", 1, FIRST_USEC, BOOT_A);
    fflush(p);
    r = wait_fd(fd, 5000);
    printf("fd readable within 5 s after append -> %d\n", r);
    printf("process -> %s\n", rv(sd_journal_process(j)));
    print_rest(j, "after append, ");
    jw_close(p);
    r = wait_fd(fd, 5000);
    printf("fd readable within 5 s after journal-remote exits -> %d\n", r);
    printf("process -> %s\n", rv(sd_journal_process(j)));
    print_rest(j, "after exit, ");
    sd_journal_close(j);
    return 0;
}
