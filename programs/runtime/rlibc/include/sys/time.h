#ifndef _SYS_TIME_H
#define _SYS_TIME_H
#include <sys/types.h>
#ifdef __cplusplus
extern "C" {
#endif
struct timeval { time_t tv_sec; long tv_usec; };
#define timerisset(t) ((t)->tv_sec || (t)->tv_usec)
#define timerclear(t) ((t)->tv_sec = 0, (t)->tv_usec = 0)
#define timercmp(a, b, CMP) \
    ((a)->tv_sec == (b)->tv_sec ? (a)->tv_usec CMP (b)->tv_usec : (a)->tv_sec CMP (b)->tv_sec)
#define timeradd(a, b, r) \
    ((r)->tv_sec = (a)->tv_sec + (b)->tv_sec, (r)->tv_usec = (a)->tv_usec + (b)->tv_usec, \
     (r)->tv_usec >= 1000000 ? ((r)->tv_sec++, (r)->tv_usec -= 1000000) : 0)
#define timersub(a, b, r) \
    ((r)->tv_sec = (a)->tv_sec - (b)->tv_sec, (r)->tv_usec = (a)->tv_usec - (b)->tv_usec, \
     (r)->tv_usec < 0 ? ((r)->tv_sec--, (r)->tv_usec += 1000000) : 0)
int gettimeofday(struct timeval *, void *);
int utimes(const char *, const struct timeval[2]);
int lutimes(const char *, const struct timeval[2]);
int futimes(int, const struct timeval[2]);
#ifdef __cplusplus
}
#endif
#include <sys/select.h>
#endif
