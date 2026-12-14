#ifndef _TIME_H
#define _TIME_H
#include <sys/types.h>
#define CLOCK_REALTIME 0
#define CLOCK_MONOTONIC 1
#define CLOCK_PROCESS_CPUTIME_ID 2
#define CLOCK_THREAD_CPUTIME_ID 3
struct timespec { time_t tv_sec; long tv_nsec; };
#ifdef __cplusplus
extern "C" {
#endif
time_t time(time_t *);
int clock_gettime(int, struct timespec *);
int nanosleep(const struct timespec *, struct timespec *);
#include <stddef.h>
struct tm { int tm_sec, tm_min, tm_hour, tm_mday, tm_mon, tm_year, tm_wday, tm_yday, tm_isdst; long tm_gmtoff; const char *tm_zone; };
typedef long clock_t;
#define CLOCKS_PER_SEC 1000000
struct tm *gmtime(const time_t *);
struct tm *gmtime_r(const time_t *, struct tm *);
struct tm *localtime(const time_t *);
struct tm *localtime_r(const time_t *, struct tm *);
time_t mktime(struct tm *);
time_t timegm(struct tm *);
double difftime(time_t, time_t);
size_t strftime(char *, size_t, const char *, const struct tm *);
char *asctime(const struct tm *);
char *ctime(const time_t *);
clock_t clock(void);
/* Local time is UTC: there is no time-zone database. */
extern char *tzname[2];
extern long timezone;
extern int daylight;
void tzset(void);

#define TIME_UTC 1
#define TIME_MONOTONIC 2
int timespec_get(struct timespec *, int);
#ifdef __cplusplus
}
#endif
#endif
