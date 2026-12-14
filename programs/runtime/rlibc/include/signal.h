#ifndef _SIGNAL_H
#define _SIGNAL_H
#include <sys/types.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
#define SIGHUP 1
#define SIGINT 2
#define SIGQUIT 3
#define SIGILL 4
#define SIGTRAP 5
#define SIGABRT 6
#define SIGBUS 7
#define SIGFPE 8
#define SIGKILL 9
#define SIGUSR1 10
#define SIGSEGV 11
#define SIGUSR2 12
#define SIGPIPE 13
#define SIGALRM 14
#define SIGTERM 15
#define SIGCHLD 17
#define SIGCONT 18
#define SIGSTOP 19
#define SIGTSTP 20
#define SIGURG 23
#define SIGWINCH 28
#define NSIG 64
#define SIG_DFL ((void (*)(int))0)
#define SIG_IGN ((void (*)(int))1)
#define SIG_ERR ((void (*)(int))-1)
typedef unsigned long sigset_t;
typedef int sig_atomic_t;
typedef struct {
  int si_signo; int si_code;
  void *si_addr;         /* faulting address for SIGSEGV/SIGBUS */
  unsigned long si_pid;
  unsigned long _reserved[4];
} siginfo_t;
struct sigaction {
  union { void (*sa_handler)(int); void (*sa_sigaction)(int, siginfo_t *, void *); };
  sigset_t sa_mask; int sa_flags; void (*sa_restorer)(void);
};
#define SA_SIGINFO 4
#define SA_ONSTACK 0x08000000
#define SA_RESTART 0x10000000 /* accepted; interrupted calls still fail with EINTR */
#define SA_NODEFER 0x40000000
#define SA_RESETHAND 0x80000000
#define SIG_BLOCK 0
#define SIG_UNBLOCK 1
#define SIG_SETMASK 2
typedef struct { void *ss_sp; int ss_flags; size_t ss_size; } stack_t;
/* The saved registers an SA_SIGINFO handler gets as its third argument (the kernel's
 * `abi::SigContext`); changes to them take effect when the handler returns. */
typedef struct {
  unsigned long r8, r9, r10, r11, r12, r13, r14, r15;
  unsigned long rdi, rsi, rbp, rbx, rdx, rax, rcx, rsp, rip, rflags;
  unsigned long mask;
} mcontext_t;
typedef struct ucontext { mcontext_t uc_mcontext; } ucontext_t;
#define SS_ONSTACK 1
#define SS_DISABLE 2
#define MINSIGSTKSZ 2048
#define SIGSTKSZ 16384
#define SEGV_MAPERR 1
#define SEGV_ACCERR 2
#define SI_USER 0
void (*signal(int, void (*)(int)))(int);
int sigaction(int, const struct sigaction *, struct sigaction *);
int sigprocmask(int, const sigset_t *, sigset_t *);
int pthread_sigmask(int, const sigset_t *, sigset_t *);
int sigsuspend(const sigset_t *);
int sigpending(sigset_t *);
int sigaltstack(const stack_t *, stack_t *);
int sigemptyset(sigset_t *); int sigfillset(sigset_t *);
int sigaddset(sigset_t *, int); int sigdelset(sigset_t *, int); int sigismember(const sigset_t *, int);
int kill(pid_t, int);
struct pthread;
int pthread_kill(struct pthread *, int);
int raise(int);
int pause(void);
#ifdef __cplusplus
}
#endif
#endif
