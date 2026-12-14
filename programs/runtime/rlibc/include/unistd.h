#ifndef _UNISTD_H
#define _UNISTD_H
#define _POSIX_VERSION 200809L
#define _POSIX_TIMERS 200809L
#define _POSIX_MONOTONIC_CLOCK 200809L
#define _POSIX_THREADS 200809L
#define _POSIX_SEMAPHORES 200809L
#include <sys/types.h>
#ifdef __cplusplus
extern "C" {
#endif
#define STDIN_FILENO 0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2
ssize_t read(int, void *, size_t);
ssize_t write(int, const void *, size_t);
int close(int);
off_t lseek(int, off_t, int);
int dup(int);
int dup2(int, int);
int unlink(const char *);
int chdir(const char *);
char *getcwd(char *, size_t);
int isatty(int);
pid_t getpid(void);
unsigned sleep(unsigned);
int usleep(unsigned);
_Noreturn void _exit(int);
#define F_OK 0
#define X_OK 1
#define W_OK 2
#define R_OK 4
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
#define _SC_ARG_MAX 0
#define _SC_PHYS_PAGES 85
#define _SC_GETPW_R_SIZE_MAX 70
#define _SC_GETGR_R_SIZE_MAX 69
#define _SC_CLK_TCK 2
#define _SC_OPEN_MAX 4
#define _SC_PAGESIZE 30
#define _SC_PAGE_SIZE 30
#define _SC_NPROCESSORS_CONF 83
#define _SC_NPROCESSORS_ONLN 84
extern char **environ;
extern char *optarg;
extern int optind, opterr, optopt;
int getopt(int, char *const[], const char *);
uid_t getuid(void); uid_t geteuid(void); gid_t getgid(void); gid_t getegid(void);
int setuid(uid_t); int setgid(gid_t);
pid_t getppid(void); pid_t getpgid(pid_t); pid_t getpgrp(void);
int setpgid(pid_t, pid_t); pid_t setsid(void);
pid_t tcgetpgrp(int); int tcsetpgrp(int, pid_t);
int access(const char *, int);
int link(const char *, const char *);
int symlink(const char *, const char *);
ssize_t readlink(const char *, char *, size_t);
int rmdir(const char *);
int unlinkat(int, const char *, int);
#define _PC_NAME_MAX 3
#define _PC_PATH_MAX 4
long pathconf(const char *, int);
int chown(const char *, uid_t, gid_t);
int lchown(const char *, uid_t, gid_t);
int fchown(int, uid_t, gid_t);
int ftruncate(int, off_t);
int truncate(const char *, off_t);
int fsync(int);
int fdatasync(int);
void sync(void);
int pipe(int[2]);
int pipe2(int[2], int);
long sysconf(int);
int getpagesize(void);
int gethostname(char *, size_t);
int sched_yield(void);
char *realpath(const char *, char *);
/* fork/exec: see fork(), execve() below once available */
pid_t fork(void);
int execve(const char *, char *const[], char *const[]);
int execv(const char *, char *const[]);
int execvp(const char *, char *const[]);
int execl(const char *, const char *, ...);
int execlp(const char *, const char *, ...);

unsigned int alarm(unsigned int);
pid_t getsid(pid_t);
#ifdef __cplusplus
}
#endif
#endif
