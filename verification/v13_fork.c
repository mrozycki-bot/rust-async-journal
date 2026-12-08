/* V13: what sd_journal_next does to the read position after an error. In a forked
 * child every call fails with -ECHILD; we call it repeatedly and look at the cursor.
 * The parent's own handle must be unaffected. */
#include "common.h"

int main(void) {
    rm_rf("/tmp/v13"); mkdir_p("/tmp/v13");
    make_standard("/tmp/v13/a.journal", "e", 10, FIRST_USEC);
    sd_journal *j;
    if (sd_journal_open_directory(&j, "/tmp/v13", 0) < 0) die("open");
    sd_journal_next(j); sd_journal_next(j);
    printf("parent before fork: at %s\n", message(j));
    fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) die("fork");
    if (pid == 0) {
        for (int k = 0; k < 3; k++) {
            char *c = NULL;
            int rn = sd_journal_next(j);
            int rc = sd_journal_get_cursor(j, &c);
            const void *d; size_t l;
            int rd = sd_journal_get_data(j, "MESSAGE", &d, &l);
            printf("child call %d: next -> %s, get_cursor -> %s, get_data -> %s\n", k + 1, rv(rn), rv(rc), rv(rd));
            free(c);
        }
        printf("child: seek_head -> %s, process -> %s\n", rv(sd_journal_seek_head(j)), rv(sd_journal_process(j)));
        fflush(stdout);
        _exit(0);
    }
    int st;
    waitpid(pid, &st, 0);
    printf("child exit: %s %d\n", WIFEXITED(st) ? "status" : "signal", WIFEXITED(st) ? WEXITSTATUS(st) : WTERMSIG(st));
    int r = sd_journal_next(j);
    printf("parent after child: next -> %s, at %s\n", rv(r), message(j));
    sd_journal_close(j);
    return 0;
}
