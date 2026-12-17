#ifndef _ASSERT_H
#define _ASSERT_H
#include <stdio.h>
#include <stdlib.h>
/* C11 spells it as a keyword with a macro here; C++ and C23 have the word built in. */
#if !defined(__cplusplus) && (!defined(__STDC_VERSION__) || __STDC_VERSION__ < 202311L)
#define static_assert _Static_assert
#endif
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
