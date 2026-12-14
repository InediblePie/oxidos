#ifndef _FCNTL_H
#define _FCNTL_H
#define AT_FDCWD (-100)
#define AT_SYMLINK_NOFOLLOW 0x100
#define AT_REMOVEDIR 0x200
#include <sys/types.h>
#ifdef __cplusplus
extern "C" {
#endif
#define O_RDONLY 0
#define O_WRONLY 1
#define O_RDWR 2
#define O_CREAT 0100
#define O_EXCL 0200
#define O_TRUNC 01000
#define O_APPEND 02000
#define O_NONBLOCK 04000
#define O_DIRECTORY 0200000
#define O_CLOEXEC 02000000
#define F_DUPFD 0
#define F_GETFD 1
#define F_SETFD 2
#define F_GETFL 3
#define F_SETFL 4
#define F_GETLK 5
#define F_SETLK 6
#define F_SETLKW 7
#define F_RDLCK 0
#define F_WRLCK 1
#define F_UNLCK 2
struct flock { short l_type, l_whence; off_t l_start, l_len; pid_t l_pid; };
#define FD_CLOEXEC 1
int open(const char *, int, ...);
/* Only AT_FDCWD and absolute paths: the kernel has no directory-relative calls. */
int openat(int, const char *, int, ...);
int fcntl(int, int, ...);
#ifdef __cplusplus
}
#endif
#endif
