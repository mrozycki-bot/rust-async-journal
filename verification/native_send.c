/* Sends entries to a journald native socket as datagrams (the native protocol: one
 * "FIELD=value\n" line per field). Usage: native_send SOCKET COUNT FIELD=value...
 * Each entry also gets SEQ=<0..COUNT-1>. Used by V5 and V6. */
#include "common.h"
#include <sys/socket.h>
#include <sys/un.h>

int main(int argc, char **argv) {
    if (argc < 4) { errno = EINVAL; die("usage: native_send SOCKET COUNT FIELD=value..."); }
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) die("socket");
    struct sockaddr_un sa = { .sun_family = AF_UNIX };
    strncpy(sa.sun_path, argv[1], sizeof sa.sun_path - 1);
    long count = strtol(argv[2], NULL, 10);
    int failed = 0;
    for (long k = 0; k < count; k++) {
        char buf[8192];
        size_t off = 0;
        for (int a = 3; a < argc; a++)
            off += (size_t)snprintf(buf + off, sizeof buf - off, "%s\n", argv[a]);
        off += (size_t)snprintf(buf + off, sizeof buf - off, "SEQ=%ld\n", k);
        /* journald's socket buffer can fill when sending fast; retry briefly. */
        int tries = 0;
        while (sendto(fd, buf, off, 0, (struct sockaddr *)&sa, sizeof sa) < 0) {
            if ((errno == EAGAIN || errno == ENOBUFS) && tries++ < 1000) { usleep(1000); continue; }
            failed++;
            break;
        }
    }
    printf("sent %ld entries to %s, %d failed\n", count - failed, argv[1], failed);
    return failed ? 1 : 0;
}
