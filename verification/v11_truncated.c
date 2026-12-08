/* V11: opening a folder whose journal file was truncated before opening. Each case
 * reads in a child process, so a crash shows up as a signal instead of ending the check. */
#include "common.h"

static uint64_t header_size(const char *path) {
    unsigned char b[8];
    FILE *f = fopen(path, "rb");
    if (!f) die("open fixture");
    if (fseek(f, 88, SEEK_SET) != 0 || fread(b, 1, 8, f) != 8) die("read header_size");
    fclose(f);
    uint64_t v = 0;
    for (int k = 7; k >= 0; k--) v = (v << 8) | b[k];
    return v;
}

static void read_in_child(const char *label, const char *dir) {
    fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) die("fork");
    if (pid == 0) {
        sd_journal *j;
        int r = sd_journal_open_directory(&j, dir, 0);
        printf("%-30s open -> %s; ", label, rv(r));
        if (r >= 0) { print_rest(j, ""); sd_journal_close(j); } else printf("\n");
        fflush(stdout);
        _exit(0);
    }
    int st;
    waitpid(pid, &st, 0);
    if (WIFSIGNALED(st)) printf("%-30s CHILD KILLED BY SIGNAL %d\n", label, WTERMSIG(st));
}

int main(void) {
    rm_rf("/tmp/v11"); mkdir_p("/tmp/v11/src");
    make_standard("/tmp/v11/src/f.journal", "e", 10, FIRST_USEC);
    struct stat st;
    if (stat("/tmp/v11/src/f.journal", &st) < 0) die("stat");
    uint64_t hs = header_size("/tmp/v11/src/f.journal");
    printf("file size %lld, header_size %llu\n", (long long)st.st_size, (unsigned long long)hs);
    uint64_t sizes[] = { 0, 100, hs, hs + 1, hs + 64, (uint64_t)st.st_size / 4, (uint64_t)st.st_size / 2,
                         (uint64_t)st.st_size * 3 / 4, (uint64_t)st.st_size - 8 };
    for (unsigned k = 0; k < sizeof sizes / sizeof *sizes; k++) {
        char dir[256], file[300], cmd[700], label[64];
        snprintf(dir, sizeof dir, "/tmp/v11/t%u", k);
        mkdir_p(dir);
        snprintf(file, sizeof file, "%s/f.journal", dir);
        snprintf(cmd, sizeof cmd, "cp /tmp/v11/src/f.journal '%s' && truncate -s %llu '%s'", file, (unsigned long long)sizes[k], file);
        if (system(cmd) != 0) die("truncate");
        snprintf(label, sizeof label, "truncated to %llu bytes", (unsigned long long)sizes[k]);
        read_in_child(label, dir);
    }
    return 0;
}
