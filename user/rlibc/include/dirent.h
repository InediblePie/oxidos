#ifndef _DIRENT_H
#define _DIRENT_H
#include <sys/types.h>
#ifdef __cplusplus
extern "C" {
#endif
struct dirent { unsigned long d_ino; unsigned char d_type; char d_name[256]; };
#define DT_UNKNOWN 0
#define DT_FIFO 1
#define DT_CHR 2
#define DT_DIR 4
#define DT_REG 8
#define DT_LNK 10
typedef struct DIR DIR;
DIR *opendir(const char *);
struct dirent *readdir(DIR *);
int closedir(DIR *);
int dirfd(DIR *);
#ifdef __cplusplus
}
#endif
#endif
