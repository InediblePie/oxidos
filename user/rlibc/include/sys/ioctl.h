#ifndef _SYS_IOCTL_H
#define _SYS_IOCTL_H
#ifdef __cplusplus
extern "C" {
#endif
#define TIOCGWINSZ 0x5413
struct winsize { unsigned short ws_row, ws_col, ws_xpixel, ws_ypixel; };
/* No terminal ioctls are implemented: every request fails with ENOTTY. */
int ioctl(int, unsigned long, ...);
#ifdef __cplusplus
}
#endif
#endif
