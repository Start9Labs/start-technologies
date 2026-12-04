#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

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
    return native_unlink(path);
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
    return result;
}
