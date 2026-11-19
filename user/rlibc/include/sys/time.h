#ifndef _SYS_TIME_H
#define _SYS_TIME_H
#include <sys/types.h>
#ifdef __cplusplus
extern "C" {
#endif
struct timeval { time_t tv_sec; long tv_usec; };
int gettimeofday(struct timeval *, void *);
int utimes(const char *, const struct timeval[2]);
int lutimes(const char *, const struct timeval[2]);
int futimes(int, const struct timeval[2]);
#ifdef __cplusplus
}
#endif
#endif
