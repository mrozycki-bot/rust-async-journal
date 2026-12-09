/* Usage: corrupt FILE REALTIME_USEC MODE
 * Finds the entry object whose realtime timestamp is REALTIME_USEC and damages it.
 * Entry object layout: ObjectHeader { u8 type; u8 flags; u8 reserved[6]; le64 size; }
 * then le64 seqnum, le64 realtime, ... so realtime sits 24 bytes after the object start.
 * MODE: "type" overwrites the object type byte, "size" sets the object size to 1,
 *       "data" damages the MESSAGE data object of that entry instead (type byte),
 *       found by searching for the MESSAGE payload given as REALTIME_USEC's 4th arg. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>

int main(int argc, char **argv) {
    if (argc < 4 || (!strcmp(argv[3], "data") && argc < 5)) { printf("usage: corrupt FILE REALTIME_USEC MODE [PAYLOAD]\n"); return 1; }
    FILE *f = fopen(argv[1], "r+b");
    if (!f) { perror("open"); return 1; }
    fseek(f, 0, SEEK_END); long n = ftell(f); rewind(f);
    unsigned char *buf = malloc(n);
    if (!buf || fread(buf, 1, n, f) != (size_t)n) { perror("read"); return 1; }
    const char *mode = argv[3];
    long hit = -1, hits = 0;
    if (!strcmp(mode, "data")) {
        /* Data object: header (16) + hash, next_hash, next_field, entry, entry_array (5*8) + n_entries (8) = 64,
         * then payload. Compact-mode files (systemd >= 252 default) add 8 more bytes, so payload is at 72.
         * Accept an offset only if the object there is a DATA object (type 1) whose size equals header + payload. */
        const char *payload = argv[4];
        size_t pl = strlen(payload);
        long offs[] = { 64, 72 };
        for (long i = 72; i + (long)pl <= n; i++) {
            if (memcmp(buf + i, payload, pl)) continue;
            for (int k = 0; k < 2; k++) {
                long s = i - offs[k];
                uint64_t size; memcpy(&size, buf + s + 8, 8);
                if (s % 8 == 0 && buf[s] == 1 && size == (uint64_t)(offs[k] + pl)) { hit = s; hits++; }
            }
        }
    } else {
        uint64_t t = strtoull(argv[2], NULL, 10);
        unsigned char le[8];
        for (int k = 0; k < 8; k++) le[k] = (t >> (8 * k)) & 0xff;
        /* Skip the file header (first 256 bytes), which holds head/tail timestamps. */
        for (long i = 256; i + 8 <= n; i += 8)
            if (!memcmp(buf + i, le, 8) && buf[i - 24] == 3 /* OBJECT_ENTRY */) { hit = i - 24; hits++; }
    }
    if (hits != 1) { printf("expected 1 match, found %ld\n", hits); return 1; }
    if (!strcmp(mode, "size")) { uint64_t one = 1; memcpy(buf + hit + 8, &one, 8); }
    else buf[hit] = 0x7f;
    printf("damaged object at offset %ld (mode %s)\n", hit, mode);
    rewind(f);
    if (fwrite(buf, 1, n, f) != (size_t)n || fclose(f) != 0) { perror("write"); return 1; }
    return 0;
}
