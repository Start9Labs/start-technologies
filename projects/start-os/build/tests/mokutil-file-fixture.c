#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void gate_operation(const char *operation, const char *path)
{
    const char *target = getenv("MOKUTIL_FIXTURE_GATE_PATH");
    const char *selected = getenv("MOKUTIL_FIXTURE_GATE_OPERATION");
    const char *directory = getenv("MOKUTIL_FIXTURE_GATE_DIRECTORY");
    const char *root = getenv("EFIVARFS_PATH");
    char ready[PATH_MAX], release[PATH_MAX], byte;
    struct stat metadata;
    struct pollfd waiting;
    int fd;

    if (!target || !selected || !directory || !root ||
        strcmp(target, path) || strcmp(selected, operation) ||
        strncmp(path, root, strlen(root)))
        return;
    if (snprintf(ready, sizeof ready, "%s/ready", directory) >= sizeof ready ||
        snprintf(release, sizeof release, "%s/release", directory) >= sizeof release)
        _exit(125);
    fd = open(release, O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0 || fstat(fd, &metadata) < 0 || !S_ISFIFO(metadata.st_mode))
        _exit(125);
    waiting = (struct pollfd){.fd = fd, .events = POLLIN};
    int notice = open(ready, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (notice < 0)
        _exit(125);
    close(notice);
    if (poll(&waiting, 1, 30000) != 1 || read(fd, &byte, 1) != 1)
        _exit(125);
    close(fd);
}

int unlink(const char *path)
{
    static int (*native_unlink)(const char *);
    const char *blocked = getenv("MOKUTIL_FIXTURE_DENY_UNLINK");

    if (blocked && strcmp(path, blocked) == 0) {
        errno = EACCES;
        return -1;
    }
    if (!native_unlink)
        native_unlink = dlsym(RTLD_NEXT, "unlink");
    if (!native_unlink) {
        errno = ENOSYS;
        return -1;
    }
    int result = native_unlink(path);
    if (result == 0)
        gate_operation("unlink", path);
    return result;
}

ssize_t write(int fd, const void *bytes, size_t size)
{
    static ssize_t (*native_write)(int, const void *, size_t);
    char descriptor[64], path[PATH_MAX];
    struct stat metadata;
    const char *root = getenv("EFIVARFS_PATH");
    ssize_t result, length;
    int flags;
    off_t end;

    if (!native_write)
        native_write = dlsym(RTLD_NEXT, "write");
    if (!native_write) {
        errno = ENOSYS;
        return -1;
    }
    result = native_write(fd, bytes, size);
    if (result < 0 || (size_t)result != size || !root)
        return result;
    snprintf(descriptor, sizeof descriptor, "/proc/self/fd/%d", fd);
    length = readlink(descriptor, path, sizeof path - 1);
    if (length < 0)
        return result;
    path[length] = 0;
    flags = fcntl(fd, F_GETFL);
    if (strncmp(path, root, strlen(root)) || flags < 0 || (flags & O_APPEND) ||
        fstat(fd, &metadata) < 0 || !S_ISREG(metadata.st_mode))
        return result;
    end = lseek(fd, 0, SEEK_CUR);
    if (end < 0 || ftruncate(fd, end) < 0)
        return -1;
    gate_operation("write", path);
    return result;
}
