/* C test program for rlibc (M17). Built twice by xtask: statically against libc.a and
 * dynamically against libc.so (-DDYNAMIC adds a dlopen check). Exits 5 on success. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <setjmp.h>
#include <time.h>
#include <math.h>
#include <pthread.h>
#include <semaphore.h>
#include <spawn.h>
#include <dirent.h>
#include <libgen.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <dlfcn.h>
#include <link.h>

static int failures;

static int count_objects(struct dl_phdr_info *info, size_t size, void *data) {
    (void)info; (void)size;
    ++*(int *)data;
    return 0;
}
#define CHECK(c) do { if (!(c)) { printf("FAILED line %d: %s\n", __LINE__, #c); failures++; } } while (0)

static int cmp_int(const void *a, const void *b) {
    int x = *(const int *)a, y = *(const int *)b;
    return (x > y) - (x < y);
}

static int exit_handler_ran;
static void on_exit_handler(void) { write(1, "atexit handler\n", 15); exit_handler_ran = 1; }

static jmp_buf jb;
static void jumper(int depth) { if (depth == 0) longjmp(jb, 7); jumper(depth - 1); }

static __thread int tls_counter = 10;

#ifdef DYNAMIC
#define SELF "/bin/ctest-dyn"
#else
#define SELF "/bin/ctest-static"
#endif

/* ---- pthreads ---- */
static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static long counter;
static int ready;
static pthread_key_t key_;
static int dtor_runs;
static void dtor(void *p) { dtor_runs += (p != NULL); }

static void *worker(void *arg) {
    long id = (long)arg;
    tls_counter += (int)id;           /* each thread has its own TLS block */
    pthread_setspecific(key_, (void *)1);
    for (int i = 0; i < 20000; i++) {
        pthread_mutex_lock(&mu);
        counter++;
        pthread_mutex_unlock(&mu);
    }
    errno = (int)id;                  /* errno is per thread */
    sched_yield();
    if (errno != (int)id) return (void *)-1;
    return (void *)(id * 10 + tls_counter);
}

static void *waiter(void *arg) {
    pthread_mutex_lock(&mu);
    while (!ready) pthread_cond_wait(&cv, &mu);
    pthread_mutex_unlock(&mu);
    return arg;
}

static pthread_barrier_t bar;
static int serial_count;
static void *barrier_worker(void *arg) {
    (void)arg;
    if (pthread_barrier_wait(&bar) == PTHREAD_BARRIER_SERIAL_THREAD) __atomic_fetch_add(&serial_count, 1, __ATOMIC_SEQ_CST);
    return NULL;
}

static sem_t sem;
static void *sem_poster(void *arg) { (void)arg; usleep(5000); sem_post(&sem); return NULL; }

static int once_runs;
static pthread_once_t once = PTHREAD_ONCE_INIT;
static void once_fn(void) { once_runs++; }

static int child_main(void) {
    char in[64];
    const char *tag = getenv("CTEST_TAG");
    printf("child tag=%s\n", tag ? tag : "(none)");
    fflush(stdout);
    if (!fgets(in, sizeof in, stdin)) return 9;
    for (char *p = in; *p; p++) *p = (char)toupper((unsigned char)*p);
    fputs(in, stdout);
    fflush(stdout);
    return 3;
}


/* ---- signals ---------------------------------------------------------------------------- */
static volatile int sig_hits, sig_last, sig_inside_blocked, sig_on_alt;
static volatile void *sig_addr; static volatile int sig_code;
static jmp_buf sig_jb;
static char alt_stack[16384] __attribute__((aligned(16)));
static void h_simple(int s) { sig_hits++; sig_last = s; }
static void h_info(int s, siginfo_t *si, void *uc) {
    (void)uc; sig_hits++; sig_last = si->si_signo; sig_code = si->si_code; sig_addr = si->si_addr;
    sigset_t cur; sigprocmask(SIG_SETMASK, 0, &cur); sig_inside_blocked = sigismember(&cur, s);
    char probe; sig_on_alt = (char *)&probe >= alt_stack && (char *)&probe < alt_stack + sizeof alt_stack;
    (void)s;
}
static void h_fault(int s, siginfo_t *si, void *uc) { (void)uc; (void)s; sig_hits++; sig_addr = si->si_addr; sig_code = si->si_code;
    char probe; sig_on_alt = (char *)&probe >= alt_stack && (char *)&probe < alt_stack + sizeof alt_stack; longjmp(sig_jb, 1); }
static void h_clobber(int s) { (void)s; __asm__ volatile("pxor %%xmm0,%%xmm0\n mov $0xdead, %%rcx\n mov $0xbeef, %%r11" ::: "xmm0", "rcx", "r11", "cc"); sig_hits++; }
static int rec_depth;
static volatile int chld_reaped_status; static volatile int chld_hits; static volatile pid_t chld_reaped;
static void h_chld(int s) { (void)s; chld_hits++; int st; chld_reaped = waitpid(-1, &st, WNOHANG); if (chld_reaped > 0) chld_reaped_status = st; }

static int recurse(int n) { volatile char pad[4096]; pad[0] = (char)n; rec_depth++; return recurse(n + 1) + pad[0]; }
static int pipefd[2];
static void *delayed_kill(void *arg) {
    sigset_t m; sigemptyset(&m); sigaddset(&m, SIGUSR1); sigaddset(&m, SIGUSR2); pthread_sigmask(SIG_BLOCK, &m, 0);
    struct timespec ts = { 0, 60 * 1000 * 1000 }; nanosleep(&ts, 0);
    kill(getpid(), (int)(long)arg);
    return 0;
}
static void *delayed_kill_then_write(void *arg) {
    delayed_kill(arg);
    struct timespec ts = { 0, 30 * 1000 * 1000 }; nanosleep(&ts, 0);
    write(pipefd[1], "x", 1);
    return 0;
}
static void signal_tests(void) {
    struct sigaction sa; memset(&sa, 0, sizeof sa);
    /* signal() + raise: the handler runs before raise returns */
    CHECK(signal(SIGUSR1, h_simple) == SIG_DFL);
    sig_hits = 0; CHECK(raise(SIGUSR1) == 0); CHECK(sig_hits == 1 && sig_last == SIGUSR1);
    CHECK(signal(SIGUSR1, SIG_IGN) == h_simple);
    raise(SIGUSR1); CHECK(sig_hits == 1);          /* ignored */
    /* SA_SIGINFO: the signal is blocked inside the handler; mask restored afterwards */
    sa.sa_sigaction = h_info; sa.sa_flags = SA_SIGINFO; sigemptyset(&sa.sa_mask);
    CHECK(sigaction(SIGUSR2, &sa, 0) == 0);
    sig_hits = 0; kill(getpid(), SIGUSR2);
    CHECK(sig_hits == 1 && sig_last == SIGUSR2 && sig_inside_blocked == 1 && sig_code == SI_USER);
    sigset_t cur; sigprocmask(SIG_SETMASK, 0, &cur); CHECK(sigismember(&cur, SIGUSR2) == 0);
    /* blocking defers delivery; sigpending reports it; unblocking delivers at once */
    sigset_t m; sigemptyset(&m); sigaddset(&m, SIGUSR2);
    sigprocmask(SIG_BLOCK, &m, 0); sig_hits = 0; raise(SIGUSR2); CHECK(sig_hits == 0);
    sigset_t pend; sigpending(&pend); CHECK(sigismember(&pend, SIGUSR2) == 1);
    sigprocmask(SIG_UNBLOCK, &m, 0); CHECK(sig_hits == 1);
    /* a fault runs a handler on the alternate stack; longjmp out of it */
    stack_t ss = { alt_stack, 0, sizeof alt_stack };
    CHECK(sigaltstack(&ss, 0) == 0);
    sa.sa_sigaction = h_fault; sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    CHECK(sigaction(SIGSEGV, &sa, 0) == 0);
    sig_hits = 0; sig_on_alt = 0; sig_addr = 0;
    if (setjmp(sig_jb) == 0) { *(volatile int *)0x10 = 1; CHECK(0); }
    CHECK(sig_hits == 1 && sig_addr == (void *)0x10 && sig_code == SEGV_MAPERR && sig_on_alt == 1);
    m = 0; sigaddset(&m, SIGSEGV); sigprocmask(SIG_UNBLOCK, &m, 0);   /* we left the handler by longjmp */
    /* stack overflow: only possible to survive because the handler has its own stack */
    sig_hits = 0; sig_on_alt = 0; rec_depth = 0;
    if (setjmp(sig_jb) == 0) { recurse(0); CHECK(0); }
    CHECK(sig_hits == 1 && sig_on_alt == 1 && rec_depth > 100);
    sigprocmask(SIG_UNBLOCK, &m, 0);
    /* divide error becomes SIGFPE */
    sa.sa_sigaction = h_fault; CHECK(sigaction(SIGFPE, &sa, 0) == 0);
    sig_hits = 0;
    if (setjmp(sig_jb) == 0) { volatile int z = 0; volatile int q = 5 / z; (void)q; CHECK(0); }
    CHECK(sig_hits == 1);
    m = 0; sigaddset(&m, SIGFPE); sigprocmask(SIG_UNBLOCK, &m, 0);
    /* a fault with the handler's signal blocked kills; not testable here. SIG_DFL restore: */
    signal(SIGSEGV, SIG_DFL); signal(SIGFPE, SIG_DFL);
    /* a blocking read is interrupted (EINTR) by a signal from another thread */
    CHECK(pipe(pipefd) == 0);
    int keep = open("/dev/null", O_RDONLY); (void)keep;
    signal(SIGUSR1, h_simple); sig_hits = 0;
    pthread_t th; pthread_create(&th, 0, delayed_kill, (void *)(long)SIGUSR1);
    char b; errno = 0; CHECK(read(pipefd[0], &b, 1) == -1 && errno == EINTR && sig_hits == 1);
    pthread_join(th, 0);
    /* sigsuspend: atomically unblock and wait */
    sigemptyset(&m); sigaddset(&m, SIGUSR1); sigprocmask(SIG_BLOCK, &m, 0);
    sig_hits = 0; pthread_create(&th, 0, delayed_kill, (void *)(long)SIGUSR1);
    sigset_t none; sigemptyset(&none); errno = 0;
    CHECK(sigsuspend(&none) == -1 && errno == EINTR && sig_hits == 1);
    sigprocmask(SIG_SETMASK, 0, &cur); CHECK(sigismember(&cur, SIGUSR1) == 1);   /* mask restored */
    sigprocmask(SIG_UNBLOCK, &m, 0); pthread_join(th, 0);
    /* every register and the SSE state survive a handler that arrives in user mode (timer path) */
    sa.sa_handler = h_clobber; sa.sa_flags = 0; sigaction(SIGUSR1, &sa, 0);
    sig_hits = 0; pthread_create(&th, 0, delayed_kill, (void *)(long)SIGUSR1);
    unsigned long rc = 0, r11v = 0, xm = 0;
    __asm__ volatile(
        "mov $0x1111222233334444, %%rcx\n mov $0x5555666677778888, %%r11\n"
        "mov $0x7777, %%rax\n movq %%rax, %%xmm0\n"
        "1: cmpl $0, %[h]\n je 1b\n"
        "mov %%rcx, %[rc]\n mov %%r11, %[r11]\n movq %%xmm0, %%rax\n mov %%rax, %[xm]\n"
        : [rc] "=m"(rc), [r11] "=m"(r11v), [xm] "=m"(xm) : [h] "m"(sig_hits) : "rax", "rcx", "r11", "xmm0", "cc", "memory");
    CHECK(rc == 0x1111222233334444UL && r11v == 0x5555666677778888UL && xm == 0x7777UL);
    pthread_join(th, 0);
    signal(SIGUSR1, SIG_DFL);
    /* SA_RESTART: the blocked read is restarted after the handler and gets the data */
    sa.sa_handler = h_simple; sa.sa_flags = SA_RESTART; sigemptyset(&sa.sa_mask); sigaction(SIGUSR1, &sa, 0);
    sig_hits = 0; pthread_create(&th, 0, delayed_kill_then_write, (void *)(long)SIGUSR1);
    char rb = 0; errno = 0; CHECK(read(pipefd[0], &rb, 1) == 1 && rb == 'x' && sig_hits == 1);
    pthread_join(th, 0);
    /* without SA_RESTART it is EINTR (checked above); nanosleep is never restarted */
    sa.sa_flags = SA_RESTART; sigaction(SIGUSR1, &sa, 0); sig_hits = 0;
    pthread_create(&th, 0, delayed_kill, (void *)(long)SIGUSR1);
    struct timespec nap = { 5, 0 }; errno = 0;
    CHECK(nanosleep(&nap, 0) == -1 && errno == EINTR && sig_hits == 1);
    pthread_join(th, 0);
    signal(SIGUSR1, SIG_DFL);
    /* SIGCHLD: delivered to the parent once the child's status can be collected */
    sa.sa_handler = h_chld; sa.sa_flags = 0; sigaction(SIGCHLD, &sa, 0);
    chld_hits = 0; chld_reaped = 0;
    pid_t kid = fork();
    if (kid == 0) _exit(7);
    CHECK(kid > 0);
    for (int i = 0; i < 200 && chld_hits == 0; i++) { struct timespec t = { 0, 10 * 1000 * 1000 }; nanosleep(&t, 0); }
    CHECK(chld_hits == 1 && chld_reaped == kid);
    CHECK(chld_reaped_status == (7 << 8));   /* the handler's waitpid(-1, WNOHANG) collected it */
    signal(SIGCHLD, SIG_DFL);
}

int main(int argc, char **argv, char **envp) {
    (void)envp;
    if (argc == 2 && strcmp(argv[1], "child") == 0) return child_main();
    CHECK(argc == 1);
    CHECK(strcmp(argv[0], "ctest") == 0);

    /* printf family */
    char buf[128];
    int n = snprintf(buf, sizeof buf, "%d|%5d|%-5d|%05d|%+d|%u|%x|%X|%#x|%o|%c|%s|%.3s|%%", -42, 42, 42, 42, 42, 4000000000u, 255, 255, 255, 8, 'z', "str", "abcdef");
    CHECK(strcmp(buf, "-42|   42|42   |00042|+42|4000000000|ff|FF|0xff|10|z|str|abc|%") == 0);
    CHECK(n == (int)strlen(buf));
    CHECK(snprintf(buf, 6, "%s", "truncated") == 9 && strcmp(buf, "trunc") == 0);
    snprintf(buf, sizeof buf, "%ld %lld %zu %hd %hhd", -1234567890123L, 9876543210LL, (size_t)77, (short)-3, (signed char)-4);
    CHECK(strcmp(buf, "-1234567890123 9876543210 77 -3 -4") == 0);
    snprintf(buf, sizeof buf, "%*d|%-*d|%.*s|%.0d", 6, 7, 4, 8, 2, "xyz", 0);
    CHECK(strcmp(buf, "     7|8   |xy|") == 0);
    snprintf(buf, sizeof buf, "%p %s", (void *)0, (char *)0);
    CHECK(strcmp(buf, "(nil) (null)") == 0);

    /* strings and ctype */
    CHECK(strlen("hello") == 5 && strchr("hello", 'l') && strrchr("hello", 'l') - strchr("hello", 'l') == 1);
    CHECK(strstr("find the needle here", "needle") != NULL && strstr("abc", "xyz") == NULL);
    char s[32] = "ab";
    strcat(s, "cd"); strncat(s, "efgh", 2);
    CHECK(strcmp(s, "abcdef") == 0);
    CHECK(memcmp("abc", "abd", 3) < 0 && memchr("abc", 'c', 3) != NULL);
    char *d = strdup("dup"); CHECK(d && strcmp(d, "dup") == 0); free(d);
    CHECK(toupper('q') == 'Q' && isdigit('7') && !isalpha('7') && isspace('\t') && isxdigit('f'));

    /* stdlib */
    CHECK(atoi("  -17x") == -17 && strtol("0x1f", NULL, 0) == 31 && strtol("777", NULL, 8) == 511);
    char *end; CHECK(strtoul("123abc", &end, 10) == 123 && *end == 'a');
    errno = 0; strtol("99999999999999999999", NULL, 10); CHECK(errno == ERANGE);
    int arr[] = {5, 3, 9, 1, 7, 2, 8};
    qsort(arr, 7, sizeof arr[0], cmp_int);
    for (int i = 1; i < 7; i++) CHECK(arr[i - 1] <= arr[i]);
    int key = 7; CHECK(bsearch(&key, arr, 7, sizeof arr[0], cmp_int) == &arr[4]);

    /* malloc */
    char *blocks[200];
    for (int i = 0; i < 200; i++) { blocks[i] = malloc(i * 37 % 5000 + 1); CHECK(blocks[i]); memset(blocks[i], i, i * 37 % 5000 + 1); CHECK(((unsigned long)blocks[i] & 15) == 0); }
    for (int i = 0; i < 200; i++) { CHECK(blocks[i][0] == (char)i); free(blocks[i]); }
    char *big = malloc(300000); CHECK(big); memset(big, 1, 300000);
    big = realloc(big, 600000); CHECK(big && big[299999] == 1); free(big);
    int *z = calloc(1000, sizeof(int)); CHECK(z && z[999] == 0); free(z);
    char *g = malloc(10); strcpy(g, "grow me"); g = realloc(g, 100); CHECK(strcmp(g, "grow me") == 0); free(g);

    signal_tests();

    /* setjmp/longjmp, errno, TLS */
    int r = setjmp(jb);
    if (r == 0) jumper(3); else CHECK(r == 7);
    CHECK(open("/definitely/not/here", O_RDONLY) == -1 && errno == ENOENT);
    CHECK(strcmp(strerror(ENOENT), "no such file or directory") == 0);
    tls_counter++; CHECK(tls_counter == 11);

    /* stdio on a real file */
    const char *path = "/tmp/ctest.txt";
    FILE *f = fopen(path, "w");
    CHECK(f != NULL);
    fprintf(f, "line one\nline %d\n", 2);
    fputs("third", f);
    CHECK(fclose(f) == 0);
    f = fopen(path, "r");
    CHECK(f != NULL);
    char line[64];
    CHECK(fgets(line, sizeof line, f) && strcmp(line, "line one\n") == 0);
    CHECK(fgets(line, sizeof line, f) && strcmp(line, "line 2\n") == 0);
    CHECK(fgetc(f) == 't' && ungetc('T', f) == 'T' && fgetc(f) == 'T');
    CHECK(fread(line, 1, 10, f) == 4 && feof(f));
    CHECK(fseek(f, 5, SEEK_SET) == 0 && fgetc(f) == 'o' && ftell(f) == 6);
    fclose(f);
    CHECK(unlink(path) == 0 && fopen(path, "r") == NULL);

    /* time and process */
    struct timespec t0, t1;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &t0) == 0);
    usleep(2000);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    CHECK((t1.tv_sec - t0.tv_sec) * 1000000000L + (t1.tv_nsec - t0.tv_nsec) >= 1000000L);
    CHECK(time(NULL) > 1600000000L && getpid() > 0);


    /* floating point: printf, strtod, scanf, math */
    snprintf(buf, sizeof buf, "%f|%.2f|%8.3f|%-8.1f|%+.1f|%e|%.3E|%g|%g|%g", 3.14159, 2.675, -1.5, 2.25, 7.0, 12345.678, 0.00012345, 100000.0, 1e-5, 0.5);
    CHECK(strcmp(buf, "3.141590|2.67|  -1.500|2.2     |+7.0|1.234568e+04|1.234E-04|100000|1e-05|0.5") == 0 || strcmp(buf, "3.141590|2.68|  -1.500|2.2     |+7.0|1.234568e+04|1.234E-04|100000|1e-05|0.5") == 0);
    snprintf(buf, sizeof buf, "%.0f %.0f %f %f %5.1f", 0.5, 1.5, 1e15, -0.0, 99.95);
    CHECK(strcmp(buf, "0 2 1000000000000000.000000 -0.000000 100.0") == 0);
    double nan_ = 0.0 / (volatile double)0.0, inf_ = 1.0 / (volatile double)0.0;
    snprintf(buf, sizeof buf, "%f %f %F", nan_, -inf_, inf_);
    CHECK(strcmp(buf, "nan -inf INF") == 0);
    CHECK(strtod("3.5e2xyz", &end) == 350.0 && *end == 'x');
    CHECK(strtod("-0.125", NULL) == -0.125 && atof("2.5") == 2.5);
    CHECK(strtod("1e400", NULL) == HUGE_VAL);
    CHECK(fabs(sin(M_PI / 2) - 1.0) < 1e-12 && fabs(sqrt(2.0) * sqrt(2.0) - 2.0) < 1e-12);
    CHECK(fabs(pow(2.0, 10.0) - 1024.0) < 1e-9 && floor(-1.5) == -2.0 && ceil(1.2) == 2.0 && fmod(7.5, 2.0) == 1.5);
    CHECK(fabs(exp(1.0) - M_E) < 1e-12 && fabs(log(M_E) - 1.0) < 1e-12 && fabs(atan2(1.0, 1.0) - M_PI / 4) < 1e-12);

    /* sscanf */
    int a1, a2; unsigned hx; char word[16]; double dv; char ch;
    CHECK(sscanf("12 -34 ff hello 2.5 Z", "%d %d %x %15s %lf %c", &a1, &a2, &hx, word, &dv, &ch) == 6);
    CHECK(a1 == 12 && a2 == -34 && hx == 255 && strcmp(word, "hello") == 0 && dv == 2.5 && ch == 'Z');
    int nn = 0; CHECK(sscanf("abc=17;", "abc=%d%n", &a1, &nn) == 1 && a1 == 17 && nn == 6);
    CHECK(sscanf("x", "%d", &a1) == 0 && sscanf("", "%d", &a1) == EOF);
    char set[16]; CHECK(sscanf("abc123", "%[a-z]%d", set, &a1) == 2 && strcmp(set, "abc") == 0 && a1 == 123);

    /* misc util: getopt, basename, setenv, time conversion */
    char *av[] = {"prog", "-a", "-b", "val", "rest", NULL};
    int opt, seen = 0; optind = 1;
    while ((opt = getopt(5, av, "ab:")) != -1) { if (opt == 'a') seen |= 1; if (opt == 'b' && strcmp(optarg, "val") == 0) seen |= 2; }
    CHECK(seen == 3 && optind == 4);
    char pcopy[] = "/usr/lib/file.c"; CHECK(strcmp(basename(pcopy), "file.c") == 0);
    char pcopy2[] = "/usr/lib/file.c"; CHECK(strcmp(dirname(pcopy2), "/usr/lib") == 0);
    CHECK(setenv("CTEST_VAR", "abc", 1) == 0 && strcmp(getenv("CTEST_VAR"), "abc") == 0 && unsetenv("CTEST_VAR") == 0 && getenv("CTEST_VAR") == NULL);
    time_t tt = 1700000000; struct tm tmv; gmtime_r(&tt, &tmv);
    CHECK(tmv.tm_year == 123 && tmv.tm_mon == 10 && tmv.tm_mday == 14 && tmv.tm_hour == 22 && tmv.tm_wday == 2);
    strftime(buf, sizeof buf, "%Y-%m-%d %H:%M:%S", &tmv);
    CHECK(strcmp(buf, "2023-11-14 22:13:20") == 0 && timegm(&tmv) == tt);

    /* files: stat, directories, rename, pipe, fcntl */
    CHECK(mkdir("/tmp/ctdir", 0755) == 0);
    FILE *wf = fopen("/tmp/ctdir/a.txt", "w"); fputs("hello", wf); fclose(wf);
    struct stat st;
    CHECK(stat("/tmp/ctdir/a.txt", &st) == 0 && S_ISREG(st.st_mode) && st.st_size == 5);
    CHECK(stat("/tmp/ctdir", &st) == 0 && S_ISDIR(st.st_mode));
    CHECK(stat("/tmp/ctdir/none", &st) == -1 && errno == ENOENT);
    CHECK(rename("/tmp/ctdir/a.txt", "/tmp/ctdir/b.txt") == 0 && access("/tmp/ctdir/a.txt", F_OK) == -1 && access("/tmp/ctdir/b.txt", R_OK) == 0);
    int names = 0; DIR *dir = opendir("/tmp/ctdir"); CHECK(dir != NULL);
    for (struct dirent *de; dir && (de = readdir(dir));) if (strcmp(de->d_name, "b.txt") == 0) names++;
    if (dir) closedir(dir);
    CHECK(names == 1);
    CHECK(unlink("/tmp/ctdir/b.txt") == 0 && rmdir("/tmp/ctdir") == 0);
    int pf[2]; CHECK(pipe(pf) == 0);
    CHECK(write(pf[1], "ping", 4) == 4);
    char pb[8] = {0}; CHECK(read(pf[0], pb, 8) == 4 && strcmp(pb, "ping") == 0);
    int fl = fcntl(pf[0], F_GETFD); CHECK(fcntl(pf[0], F_SETFD, fl | FD_CLOEXEC) == 0 && (fcntl(pf[0], F_GETFD) & FD_CLOEXEC));
    close(pf[0]); close(pf[1]);

    /* posix_spawn with a pipe in each direction, popen, system */
    {
        int in_[2], out_[2];
        CHECK(pipe(in_) == 0 && pipe(out_) == 0);
        posix_spawn_file_actions_t fa; posix_spawn_file_actions_init(&fa);
        posix_spawn_file_actions_adddup2(&fa, in_[0], 0);
        posix_spawn_file_actions_adddup2(&fa, out_[1], 1);
        posix_spawn_file_actions_addclose(&fa, in_[1]);
        posix_spawn_file_actions_addclose(&fa, out_[0]);
        char *cargv[] = {"ctest", "child", NULL};
        char *cenv[] = {"CTEST_TAG=spawned", NULL};
        pid_t cp = 0;
        CHECK(posix_spawn(&cp, SELF, &fa, NULL, cargv, cenv) == 0 && cp > 0);
        posix_spawn_file_actions_destroy(&fa);
        close(in_[0]); close(out_[1]);
        CHECK(write(in_[1], "mixed Case\n", 11) == 11);
        close(in_[1]);
        char all[128]; int got = 0, k;
        while ((k = (int)read(out_[0], all + got, sizeof all - 1 - got)) > 0) got += k;
        all[got] = 0; close(out_[0]);
        CHECK(strcmp(all, "child tag=spawned\nMIXED CASE\n") == 0);
        int status = 0;
        CHECK(waitpid(cp, &status, 0) == cp && WIFEXITED(status) && WEXITSTATUS(status) == 3);
        CHECK(posix_spawn(&cp, "/bin/does-not-exist", NULL, NULL, cargv, cenv) != 0);

        if (fcntl(0, F_GETFD) < 0) CHECK(open("/dev/null", O_RDONLY) == 0);   /* selftest children have no stdin */
        FILE *p = popen("echo from popen", "r");
        CHECK(p != NULL);
        if (p) { char pl[64] = {0}; fgets(pl, sizeof pl, p); if (strcmp(pl, "from popen\n")) printf("popen got [%s]\n", pl); CHECK(strcmp(pl, "from popen\n") == 0); int ps = pclose(p); printf("pclose status %d\n", ps); CHECK(WEXITSTATUS(ps) == 0); }
        int sr = system("exit 4");
        CHECK(WIFEXITED(sr) && WEXITSTATUS(sr) == 4);
    }

    /* pthreads */
    {
        pthread_t th[4];
        CHECK(pthread_key_create(&key_, dtor) == 0);
        for (long i = 0; i < 4; i++) CHECK(pthread_create(&th[i], NULL, worker, (void *)(i + 1)) == 0);
        for (long i = 0; i < 4; i++) { void *rv; CHECK(pthread_join(th[i], &rv) == 0); CHECK((long)rv == (i + 1) * 10 + 10 + (i + 1)); }
        CHECK(counter == 80000);
        CHECK(dtor_runs == 4);
        CHECK(tls_counter == 11);   /* the main thread's copy is untouched */

        pthread_t w1, w2;
        pthread_create(&w1, NULL, waiter, (void *)5); pthread_create(&w2, NULL, waiter, (void *)6);
        usleep(10000);
        pthread_mutex_lock(&mu); ready = 1; pthread_cond_broadcast(&cv); pthread_mutex_unlock(&mu);
        void *r1, *r2; pthread_join(w1, &r1); pthread_join(w2, &r2);
        CHECK((long)r1 == 5 && (long)r2 == 6);

        pthread_mutex_t rm; pthread_mutexattr_t ma; pthread_mutexattr_init(&ma); pthread_mutexattr_settype(&ma, PTHREAD_MUTEX_RECURSIVE);
        pthread_mutex_init(&rm, &ma);
        CHECK(pthread_mutex_lock(&rm) == 0 && pthread_mutex_lock(&rm) == 0 && pthread_mutex_unlock(&rm) == 0 && pthread_mutex_unlock(&rm) == 0);
        CHECK(pthread_mutex_trylock(&mu) == 0 && pthread_mutex_trylock(&mu) == EBUSY && pthread_mutex_unlock(&mu) == 0);

        pthread_barrier_init(&bar, NULL, 4);
        pthread_t bt[4];
        for (int i = 0; i < 4; i++) pthread_create(&bt[i], NULL, barrier_worker, NULL);
        for (int i = 0; i < 4; i++) pthread_join(bt[i], NULL);
        CHECK(serial_count == 1);

        sem_init(&sem, 0, 0);
        pthread_t sp; pthread_create(&sp, NULL, sem_poster, NULL);
        CHECK(sem_wait(&sem) == 0); pthread_join(sp, NULL);
        CHECK(sem_trywait(&sem) == -1 && errno == EAGAIN);

        pthread_once(&once, once_fn); pthread_once(&once, once_fn);
        CHECK(once_runs == 1);

        pthread_rwlock_t rw = PTHREAD_RWLOCK_INITIALIZER;
        CHECK(pthread_rwlock_rdlock(&rw) == 0 && pthread_rwlock_tryrdlock(&rw) == 0 && pthread_rwlock_trywrlock(&rw) == EBUSY);
        pthread_rwlock_unlock(&rw); pthread_rwlock_unlock(&rw);
        CHECK(pthread_rwlock_wrlock(&rw) == 0 && pthread_rwlock_unlock(&rw) == 0);

        /* timed wait really times out */
        struct timespec dl; clock_gettime(CLOCK_REALTIME, &dl); dl.tv_nsec += 20000000; if (dl.tv_nsec >= 1000000000) { dl.tv_sec++; dl.tv_nsec -= 1000000000; }
        pthread_mutex_lock(&mu); ready = 0;
        CHECK(pthread_cond_timedwait(&cv, &mu, &dl) == ETIMEDOUT);
        pthread_mutex_unlock(&mu);
    }

#ifdef DYNAMIC
    void *h = dlopen("libplug.so", RTLD_NOW);
    CHECK(h != NULL);
    long (*add)(long, long) = (long (*)(long, long))dlsym(h, "plug_add");
    CHECK(add && add(20, 22) == 42);
    CHECK(dlsym(RTLD_DEFAULT, "printf") != NULL);
    {
        Dl_info di;
        CHECK(dladdr((void *)add, &di) == 1 && strcmp(di.dli_sname, "plug_add") == 0 && strstr(di.dli_fname, "libplug.so") != NULL);
    }
    dlclose(h);
#else
    /* A static program cannot load objects; the C library says so instead of crashing. */
    CHECK(dlopen("libplug.so", RTLD_NOW) == NULL);
    { const char *e = dlerror(); CHECK(e != NULL && strstr(e, "statically linked") != NULL); }
    CHECK(dlerror() == NULL);
#endif
    { int objs = 0; dl_iterate_phdr(count_objects, &objs);
#ifdef DYNAMIC
      CHECK(objs >= 3); /* program, ld-rustos.so, libc.so */
#else
      CHECK(objs == 1);
#endif
    }

    atexit(on_exit_handler);
    if (failures) { printf("ctest: %d failure(s)\n", failures); return 1; }
#ifdef DYNAMIC
    printf("ctest ok (dynamic)\n");
#else
    printf("ctest ok (static)\n");
#endif
    return 5;
}
