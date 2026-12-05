#ifndef _CTYPE_H
#define _CTYPE_H
#ifdef __cplusplus
extern "C" {
#endif
int isalpha(int); int isdigit(int); int isalnum(int); int isspace(int); int isupper(int);
int islower(int); int isprint(int); int isgraph(int); int ispunct(int); int iscntrl(int);
int isxdigit(int); int isblank(int); int toupper(int); int tolower(int);
#ifdef __cplusplus
}
#endif
#endif
