#ifndef _POLL_H
#define _POLL_H
#ifdef __cplusplus
extern "C" {
#endif
struct pollfd { int fd; short events; short revents; };
#define POLLIN 1
#define POLLPRI 2
#define POLLOUT 4
#define POLLERR 8
#define POLLHUP 16
#define POLLNVAL 32
int poll(struct pollfd *, unsigned long, int);
#ifdef __cplusplus
}
#endif
#endif
