/* V16: (a) the fd from sd_journal_get_fd keeps its number and stays open while files
 * are added, rotated (renamed to an archive name) and deleted; (b) an entry added after
 * get_fd but before the first wait is not missed; (c) what happens if get_fd is only
 * called after the file was added. */
#include "common.h"

static void check(sd_journal *j, int fd0, const char *step) {
    int r = sd_journal_process(j);
    int fd = sd_journal_get_fd(j);
    int open_ = fcntl(fd0, F_GETFD) >= 0;
    printf("  %-34s process -> %-3s get_fd -> %s (%s), original fd %s\n", step, rv(r), rv(fd),
           fd == fd0 ? "same" : "CHANGED", open_ ? "open" : "CLOSED");
}

int main(void) {
    sd_journal *j;
    rm_rf("/tmp/v16"); mkdir_p("/tmp/v16/a");
    make_standard("/tmp/v16/a/one.journal", "one", 3, FIRST_USEC);
    if (sd_journal_open_directory(&j, "/tmp/v16/a", 0) < 0) die("open");
    int fd0 = sd_journal_get_fd(j);
    printf("(a) get_fd -> %s\n", rv(fd0));
    move_in_standard("/tmp/v16/a", "two.journal", "two", 3, FIRST_USEC + 10000000ULL);
    check(j, fd0, "after a file was added");
    if (rename("/tmp/v16/a/two.journal", "/tmp/v16/a/two@0000000000000001-0000000000000001.journal~") < 0) die("rename");
    move_in_standard("/tmp/v16/a", "three.journal", "three", 3, FIRST_USEC + 20000000ULL);
    check(j, fd0, "after rotation (rename + new file)");
    if (unlink("/tmp/v16/a/one.journal") < 0) die("unlink");
    check(j, fd0, "after a file was deleted");
    print_rest(j, "  entries now: ");
    sd_journal_close(j);
    printf("  after sd_journal_close: original fd %s\n", fcntl(fd0, F_GETFD) >= 0 ? "still open" : "closed");

    mkdir_p("/tmp/v16/b");
    make_standard("/tmp/v16/b/one.journal", "one", 2, FIRST_USEC);
    if (sd_journal_open_directory(&j, "/tmp/v16/b", 0) < 0) die("open");
    int fd = sd_journal_get_fd(j);
    print_rest(j, "(b) get_fd first; ");
    move_in_standard("/tmp/v16/b", "two.journal", "two", 2, FIRST_USEC + 10000000ULL);
    printf("    file added before any wait; fd readable now -> %d\n", wait_fd(fd, 0));
    printf("    process -> %s\n", rv(sd_journal_process(j)));
    print_rest(j, "    ");
    sd_journal_close(j);

    mkdir_p("/tmp/v16/c");
    make_standard("/tmp/v16/c/one.journal", "one", 2, FIRST_USEC);
    if (sd_journal_open_directory(&j, "/tmp/v16/c", 0) < 0) die("open");
    print_rest(j, "(c) no get_fd yet; ");
    move_in_standard("/tmp/v16/c", "two.journal", "two", 2, FIRST_USEC + 10000000ULL);
    fd = sd_journal_get_fd(j);
    printf("    file added, then get_fd -> %s; fd readable now -> %d\n", rv(fd), wait_fd(fd, 0));
    printf("    process -> %s\n", rv(sd_journal_process(j)));
    print_rest(j, "    ");
    sd_journal_close(j);
    return 0;
}
