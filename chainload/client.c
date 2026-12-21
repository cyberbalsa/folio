// SPDX-License-Identifier: GPL-2.0-only
#include <errno.h>
#include <fcntl.h>
#include <linux/watchdog.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define COMMIT 0x505701UL
#define CLEAR 0x505702UL
static void die(const char *what) { perror(what); exit(1); }
static uint32_t le32(const unsigned char *p)
{ return (uint32_t)p[0] | (uint32_t)p[1]<<8 | (uint32_t)p[2]<<16 | (uint32_t)p[3]<<24; }
static uint32_t be32(const unsigned char *p)
{ return (uint32_t)p[3] | (uint32_t)p[2]<<8 | (uint32_t)p[1]<<16 | (uint32_t)p[0]<<24; }

int main(int argc, char **argv)
{
    struct stat st;
    int jump = argc >= 4 && !strcmp(argv[3], "--commit");
    if ((argc != 4 && argc != 5) || (!jump && strcmp(argv[3], "--stage-only"))) return 2;
    setvbuf(stdout, NULL, _IONBF, 0);
    int image = open(argv[2], O_RDONLY | O_NOFOLLOW);
    if (image < 0 || fstat(image, &st)) die("image");
    if (!S_ISREG(st.st_mode) || st.st_size < 88 || st.st_size > 8*1024*1024) return 2;
    size_t size = st.st_size;
    unsigned char *data = mmap(NULL, size, PROT_READ, MAP_PRIVATE, image, 0);
    if (data == MAP_FAILED) die("map image");
    uint32_t start = le32(data + 40), end = le32(data + 44);
    if (le32(data + 36) != 0x016f2818 || end <= start) return 2;
    size_t zsize = end - start;
    if (zsize > size - 40 || be32(data + zsize) != 0xd00dfeed ||
        be32(data + zsize + 4) != size - zsize) return 2;
    int fd = open(argv[1], O_RDWR | O_NOFOLLOW);
    if (fd < 0) die("handoff device");
    if (write(fd, data, size) != (ssize_t)size) die("stage image");
    unsigned char buffer[4096];
    size_t pos = 0;
    while (pos < size) {
        ssize_t n = read(fd, buffer, sizeof buffer);
        if (n <= 0 || (size_t)n > size - pos || memcmp(data + pos, buffer, n))
            die("readback mismatch");
        pos += n;
    }
    if (read(fd, buffer, 1) != 0) die("readback EOF");
    printf("PW1 CHAIN verified %zu staged bytes\n", pos);
    if (!jump) {
        /* Duplicate load must fail without replacing the verified image. */
        errno = 0;
        if (write(fd, data, size) != -1 || errno != EBUSY) return 3;
        if (ioctl(fd, CLEAR, 0)) die("clear");
        puts("PW1 CHAIN staging cleared; stock kernel still running");
        return 0;
    }
    sync();
    int watchdog = open(argc == 5 ? argv[4] : "/dev/watchdog", O_WRONLY | O_NOFOLLOW);
    int seconds = 30, actual = 0;
    if (watchdog < 0 || ioctl(watchdog, WDIOC_SETTIMEOUT, &seconds) ||
        ioctl(watchdog, WDIOC_GETTIMEOUT, &actual) || actual != 30 ||
        ioctl(watchdog, WDIOC_KEEPALIVE, &actual)) die("watchdog arm");
    puts("PW1 CHAIN watchdog=30s; requesting handoff");
    if (ioctl(fd, COMMIT, 0)) {
        int saved = errno, stock_timeout = 127;
        /* Stock's internal timer still runs if commit was rejected. */
        ioctl(watchdog, WDIOC_SETTIMEOUT, &stock_timeout);
        ioctl(fd, CLEAR, 0);
        errno = saved;
        die("commit refused");
    }
    return 1;
}
