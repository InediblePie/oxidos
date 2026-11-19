/* fork/exec tests for the kernel and rlibc (ADR 0008). Built statically (cfork-static) and
 * dynamically (cfork-dyn). Exits 5 on success. Children report problems through their exit
 * status (non-zero = failure). */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <pthread.h>
#include <signal.h>
#include <sys/wait.h>
#include <sys/mman.h>

#ifdef DYNAMIC
#define CTEST "/bin/ctest-dyn"
#else
#define CTEST "/bin/ctest-static"
#endif

static int failures;
#define CHECK(c) do { if (!(c)) { printf("FAILED line %d: %s\n", __LINE__, #c); failures++; } } while (0)
/* In a child: report failure through the exit status. */
#define CCHECK(c, code) do { if (!(c)) _exit(code); } while (0)

static int global = 100;
static __thread int tls_val = 7;

static int wait_status(pid_t pid) {
    int st = -1;
    if (waitpid(pid, &st, 0) != pid) return -1;
    return WIFEXITED(st) ? WEXITSTATUS(st) : 1000 + st;
}

/* ---- 1. copy-on-write isolation, both directions ---- */
static void test_cow(void) {
    int local = 1;
    char *heap = malloc(3 * 4096);
    memset(heap, 'p', 3 * 4096);
    int to_child[2], to_parent[2];
    CHECK(pipe(to_child) == 0 && pipe(to_parent) == 0);
    pid_t pid = fork();
    if (pid == 0) {
        char b;
        /* The parent changes everything right after the fork; we must still see the old values. */
        CCHECK(read(to_child[0], &b, 1) == 1, 10);
        CCHECK(global == 100 && local == 1 && heap[0] == 'p' && heap[3 * 4096 - 1] == 'p' && tls_val == 7, 11);
        /* Now the child writes; the parent must not see it. */
        global = 200; local = 2; heap[4096] = 'c'; tls_val = 8;
        CCHECK(write(to_parent[1], "x", 1) == 1, 12);
        CCHECK(read(to_child[0], &b, 1) == 1, 13);
        _exit(global == 200 && local == 2 && heap[4096] == 'c' && tls_val == 8 ? 0 : 14);
    }
    CHECK(pid > 0);
    global = 101; local = 11; heap[0] = 'P'; heap[3 * 4096 - 1] = 'Q'; tls_val = 70;
    CHECK(write(to_child[1], "x", 1) == 1);
    char b;
    CHECK(read(to_parent[0], &b, 1) == 1);
    CHECK(global == 101 && local == 11 && heap[4096] == 'p' && tls_val == 70);
    CHECK(write(to_child[1], "y", 1) == 1);
    CHECK(wait_status(pid) == 0);
    free(heap);
    close(to_child[0]); close(to_child[1]); close(to_parent[0]); close(to_parent[1]);
    global = 100; tls_val = 7;
}

/* ---- 2. a big address space; sharing means this must not need 2x memory ---- */
static void test_big(void) {
    size_t len = 24u << 20;
    unsigned char *m = malloc(len);
    CHECK(m != NULL);
    for (size_t i = 0; i < len; i += 4096) m[i] = (unsigned char)(i / 4096);
    pid_t pid = fork();
    if (pid == 0) {
        for (size_t i = 0; i < len; i += 8192) m[i] ^= 0xff;   /* touches half of the pages */
        for (size_t i = 4096; i < len; i += 8192) CCHECK(m[i] == (unsigned char)(i / 4096), 20);
        _exit(0);
    }
    CHECK(wait_status(pid) == 0);
    for (size_t i = 0; i < len; i += 4096) if (m[i] != (unsigned char)(i / 4096)) { CHECK(0 && "parent page changed"); break; }
    free(m);
}

/* ---- 3. fork from a process with other threads ---- */
static volatile long ticker;
static volatile int stop_ticker;
static void *tick_thread(void *a) { (void)a; while (!stop_ticker) { ticker++; usleep(500); } return NULL; }

static void test_threads(void) {
    pthread_t t;
    CHECK(pthread_create(&t, NULL, tick_thread, NULL) == 0);
    usleep(5000);
    CHECK(ticker > 0);
    pid_t pid = fork();
    if (pid == 0) {
        /* Only the forking thread exists here: the ticker does not advance. */
        long a = ticker;
        usleep(20000);
        CCHECK(ticker == a, 30);
        void *p = malloc(100000);              /* the heap lock must be usable */
        CCHECK(p != NULL, 31);
        memset(p, 1, 100000);
        free(p);
        FILE *f = fopen("/tmp/cfork-child.txt", "w");   /* so must the stream list */
        CCHECK(f != NULL, 32);
        fputs("x", f); fclose(f); unlink("/tmp/cfork-child.txt");
        _exit(0);
    }
    CHECK(wait_status(pid) == 0);
    /* 50 ms: several timer ticks, so this holds even when the kernel's clock has only tick
     * resolution (then the ticker's usleep(500) lasts until the next tick). */
    long a = ticker; usleep(50000);
    CHECK(ticker > a);                          /* the parent's thread kept running */
    stop_ticker = 1;
    pthread_join(t, NULL);
}

/* ---- 4. fork + exec with pipes; close-on-exec; exec failure leaves the process intact ---- */
static void test_exec(void) {
    int in_[2], out_[2], cloexec[2];
    CHECK(pipe(in_) == 0 && pipe(out_) == 0 && pipe2(cloexec, O_CLOEXEC) == 0);
    pid_t pid = fork();
    if (pid == 0) {
        CCHECK(dup2(in_[0], 0) == 0 && dup2(out_[1], 1) == 1, 40);
        close(in_[0]); close(in_[1]); close(out_[0]); close(out_[1]);
        char *argv[] = {"ctest", "child", NULL};
        char *envp[] = {"CTEST_TAG=forked", NULL};
        /* A failed exec returns and the process carries on. */
        CCHECK(execve("/bin/does-not-exist", argv, envp) == -1 && errno == ENOENT, 41);
        execve(CTEST, argv, envp);
        _exit(42);
    }
    close(in_[0]); close(out_[1]); close(cloexec[1]);   /* our copy of the write end */
    CHECK(write(in_[1], "via fork\n", 9) == 9);
    close(in_[1]);
    char all[128]; int got = 0, k;
    while ((k = (int)read(out_[0], all + got, sizeof all - 1 - got)) > 0) got += k;
    all[got] = 0;
    if (strcmp(all, "child tag=forked\nVIA FORK\n")) printf("exec output [%s]\n", all);
    CHECK(strcmp(all, "child tag=forked\nVIA FORK\n") == 0);
    char c;
    CHECK(read(cloexec[0], &c, 1) == 0);                /* EOF: the exec closed the child's end */
    int est = wait_status(pid);
    if (est != 3) printf("exec child status %d\n", est);
    CHECK(est == 3);
    close(in_[1]); close(out_[0]); close(cloexec[0]);
}

/* exec in a process that has other threads: they must vanish */
static void *spin_thread(void *a) { (void)a; for (;;) usleep(100); return NULL; }
static void test_exec_threads(void) {
    int out_[2];
    CHECK(pipe(out_) == 0);
    pid_t pid = fork();
    if (pid == 0) {
        pthread_t t;
        CCHECK(pthread_create(&t, NULL, spin_thread, NULL) == 0, 50);
        CCHECK(dup2(out_[1], 1) == 1, 51);
        int devnull = open("/dev/null", O_RDONLY);
        CCHECK(dup2(devnull, 0) == 0, 52);
        char *argv[] = {"ctest", "child", NULL};
        execv(CTEST, argv);
        _exit(53);
    }
    close(out_[1]);
    char all[64]; int got = 0, k;
    while ((k = (int)read(out_[0], all + got, sizeof all - 1 - got)) > 0) got += k;
    all[got] = 0;
    CHECK(strncmp(all, "child tag=", 10) == 0);
    int st = wait_status(pid);
    CHECK(st == 9);               /* ctest "child" returns 9 when stdin is empty */
    close(out_[0]);
}

/* ---- 5. children that die by a fault or a signal ---- */
static void test_deaths(void) {
    pid_t pid = fork();
    if (pid == 0) { volatile int *p = NULL; *p = 1; _exit(0); }
    CHECK(wait_status(pid) == 128 + 11);
    pid = fork();
    if (pid == 0) { for (;;) usleep(1000); }
    usleep(5000);
    CHECK(kill(pid, SIGKILL) == 0);
    int st; CHECK(waitpid(pid, &st, 0) == pid && WIFSIGNALED(st) && WTERMSIG(st) == 9);
    /* abort() in a child */
    pid = fork();
    if (pid == 0) { abort(); }
    CHECK(wait_status(pid) == 134);
}

/* ---- 6. mappings: private stays private, shared stays shared, FPU state travels ---- */
static void test_mappings(void) {
    char *priv = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(priv != MAP_FAILED);
    priv[0] = 'a';
    int fd = open("/tmp/cfork-shared", O_RDWR | O_CREAT | O_TRUNC, 0644);
    CHECK(fd >= 0 && ftruncate(fd, 4096) == 0);
    char *sh = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    CHECK(sh != MAP_FAILED);
    sh[0] = 's';
    volatile double d = 1.5;
    pid_t pid = fork();
    if (pid == 0) {
        priv[0] = 'z';                       /* private: invisible to the parent */
        sh[0] = 'S';                         /* shared: visible to the parent */
        CCHECK(d * 2.0 == 3.0, 60);
        d = 9.25;
        _exit(0);
    }
    CHECK(wait_status(pid) == 0);
    CHECK(priv[0] == 'a');
    CHECK(sh[0] == 'S');
    CHECK(d == 1.5);
    munmap(priv, 8192); munmap(sh, 4096); close(fd); unlink("/tmp/cfork-shared");
}

/* ---- 7. many forks in a row (leaks show up in the kernel's frame check) ---- */
static void test_many(void) {
    for (int i = 0; i < 40; i++) {
        pid_t pid = fork();
        if (pid == 0) { global = i; _exit(i % 7); }
        CHECK(wait_status(pid) == i % 7);
    }
    /* siblings running at the same time */
    pid_t kids[8];
    for (int i = 0; i < 8; i++) {
        kids[i] = fork();
        if (kids[i] == 0) { usleep(1000 * (8 - i)); _exit(20 + i); }
    }
    for (int i = 7; i >= 0; i--) CHECK(wait_status(kids[i]) == 20 + i);
    CHECK(wait(NULL) == -1 && errno == ECHILD);
}

int main(void) {
    /* selftest children have no stdin; keep fd 0 occupied so pipe() never returns it */
    if (fcntl(0, F_GETFD) < 0) open("/dev/null", O_RDONLY);
    test_cow();
    test_big();
    test_threads();
    test_exec();
    test_exec_threads();
    test_deaths();
    test_mappings();
    test_many();
    if (failures) { printf("cfork: %d failure(s)\n", failures); return 1; }
#ifdef DYNAMIC
    printf("cfork ok (dynamic)\n");
#else
    printf("cfork ok (static)\n");
#endif
    return 5;
}
