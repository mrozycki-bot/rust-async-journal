/* V7 and V18: the journal fd's flags, sd_journal_get_events, sd_journal_get_timeout,
 * and the file system type of the folder (a finite timeout needs a network file
 * system, per libsystemd's source). */
#include "common.h"
#include <sys/vfs.h>

int main(void) {
    rm_rf("/tmp/v07"); mkdir_p("/tmp/v07");
    make_standard("/tmp/v07/a.journal", "e", 3, FIRST_USEC);
    sd_journal *j;
    int r = sd_journal_open_directory(&j, "/tmp/v07", 0);
    if (r < 0) { printf("open_directory -> %s\n", rv(r)); return 0; }
    int fd = sd_journal_get_fd(j);
    printf("get_fd -> %s\n", rv(fd));
    if (fd >= 0) {
        int fl = fcntl(fd, F_GETFL), fdfl = fcntl(fd, F_GETFD);
        printf("O_NONBLOCK %s, FD_CLOEXEC %s\n", (fl & O_NONBLOCK) ? "set" : "NOT set", (fdfl & FD_CLOEXEC) ? "set" : "NOT set");
        char link[64], target[256];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        ssize_t n = readlink(link, target, sizeof target - 1);
        if (n > 0) { target[n] = 0; printf("fd refers to %s\n", target); }
    }
    int ev = sd_journal_get_events(j);
    printf("get_events -> %s (POLLIN is %d)\n", rv(ev), POLLIN);
    uint64_t t = 0;
    r = sd_journal_get_timeout(j, &t);
    printf("get_timeout -> %s, timeout %s\n", rv(r), t == UINT64_MAX ? "UINT64_MAX" : "finite");
    struct statfs sf;
    if (statfs("/tmp/v07", &sf) == 0)
        printf("file system type of the folder: 0x%lx\n", (unsigned long)sf.f_type);
    sd_journal_close(j);
    return 0;
}
