#ifndef _SEMAPHORE_H
#define _SEMAPHORE_H
#ifdef __cplusplus
extern "C" {
#endif
typedef struct { unsigned value, pad; } sem_t;
int sem_init(sem_t *, int, unsigned); int sem_destroy(sem_t *);
int sem_post(sem_t *); int sem_wait(sem_t *); int sem_trywait(sem_t *);
int sem_getvalue(sem_t *, int *);
#ifdef __cplusplus
}
#endif
#endif
