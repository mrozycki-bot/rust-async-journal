/* For V5: leaves a file descriptor open at exit, so we can see whether
 * valgrind --track-fds=yes --error-exitcode=1 turns that into a failing exit code. */
#include <fcntl.h>
int main(void) { return open("/dev/null", O_RDONLY) < 0; }
