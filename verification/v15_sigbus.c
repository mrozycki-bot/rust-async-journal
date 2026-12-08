/* V15: a reader has the journal file mapped; the file is truncated while it reads.
 * Which signal, if any, ends the reader? */
#include "common.h"
#include <signal.h>

int main(void) {
    rm_rf("/tmp/v15"); mkdir_p("/tmp/v15");
    make_standard("/tmp/v15/a.journal", "e", 3000, FIRST_USEC);
    int to_parent[2], to_child[2];
    if (pipe(to_parent) < 0 || pipe(to_child) < 0) die("pipe");
    fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) die("fork");
    if (pid == 0) {
        sd_journal *j;
        if (sd_journal_open_directory(&j, "/tmp/v15", 0) < 0) _exit(3);
        sd_journal_next(j);
        printf("child: first entry %s\n", message(j));
        fflush(stdout);
        char c = 'r';
        if (write(to_parent[1], &c, 1) != 1 || read(to_child[0], &c, 1) != 1) _exit(4);
        int n = 0, e = 0;
        for (int calls = 0; calls < 5000; calls++) {
            int r = sd_journal_next(j);
            if (r == 0) break;
            if (r < 0) { e++; continue; }
            const void *d; size_t l;
            if (sd_journal_get_data(j, "MESSAGE", &d, &l) < 0) e++; else n++;
        }
        printf("child: after truncation read %d entries, %d errors\n", n, e);
        fflush(stdout);
        _exit(0);
    }
    char c;
    if (read(to_parent[0], &c, 1) != 1) die("sync");
    if (truncate("/tmp/v15/a.journal", 4096) < 0) die("truncate");
    printf("parent: truncated the file to 4096 bytes\n");
    fflush(stdout);
    if (write(to_child[1], &c, 1) != 1) die("sync");
    int st;
    waitpid(pid, &st, 0);
    if (WIFSIGNALED(st))
        printf("child killed by signal %d (%s)\n", WTERMSIG(st), WTERMSIG(st) == SIGBUS ? "SIGBUS" : "other");
    else
        printf("child exited with status %d\n", WEXITSTATUS(st));
    return 0;
}
