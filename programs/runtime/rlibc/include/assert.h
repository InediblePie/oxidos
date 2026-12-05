#ifndef _ASSERT_H
#define _ASSERT_H
#include <stdio.h>
#include <stdlib.h>
#ifdef __cplusplus
extern "C" {
#endif
#ifdef NDEBUG
#define assert(c) ((void)0)
#else
#define assert(c) ((c) ? (void)0 : (fprintf(stderr, "assertion failed: %s (%s:%d)\n", #c, __FILE__, __LINE__), abort()))
#endif
#ifdef __cplusplus
}
#endif
#endif
