#ifndef _SYS_SELECT_H
#define _SYS_SELECT_H
#include <sys/types.h>
#include <sys/time.h>
#ifdef __cplusplus
extern "C" {
#endif
#define FD_SETSIZE 1024
typedef struct { unsigned long __bits[FD_SETSIZE / 64]; } fd_set;
#define FD_ZERO(s) do { for (unsigned __i = 0; __i < FD_SETSIZE / 64; __i++) (s)->__bits[__i] = 0; } while (0)
#define FD_SET(d, s) ((s)->__bits[(d) / 64] |= 1UL << ((d) % 64))
#define FD_CLR(d, s) ((s)->__bits[(d) / 64] &= ~(1UL << ((d) % 64)))
#define FD_ISSET(d, s) (((s)->__bits[(d) / 64] >> ((d) % 64)) & 1)
int select(int, fd_set *, fd_set *, fd_set *, struct timeval *);
#ifdef __cplusplus
}
#endif
#endif
