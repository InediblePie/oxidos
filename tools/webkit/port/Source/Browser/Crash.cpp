/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "Crash.h"

#include <algorithm>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#include <map>
#include <vector>
#include <pthread.h>
#include <signal.h>
#include <ucontext.h>
#include <unistd.h>

extern "C" {
// The linker's marks around the program's code.
extern const char __ehdr_start[];
extern const char etext[];
int main(int, char**);
}

namespace Browser {

namespace {

const char* s_role = "browser";

void say(const char* format, unsigned long value)
{
    char line[64];
    int length = snprintf(line, sizeof(line), format, value);
    if (length > 0)
        (void)!write(2, line, static_cast<size_t>(length));
}

// Prints where the program was: the faulting address, then whatever on the stack points into the
// code (there are no frame pointers to follow). `tools/webkit/symbolize.sh` names them.
void crashed(int number, siginfo_t*, void* context)
{
    auto* registers = &static_cast<ucontext_t*>(context)->uc_mcontext;
    say("\ncrash: signal %lu in the ", static_cast<unsigned long>(number));
    (void)!write(2, s_role, __builtin_strlen(s_role));
    say(" process; main 0x%lx\n", reinterpret_cast<unsigned long>(&main));
    say("crash: 0x%lx", registers->rip);
    auto start = reinterpret_cast<uintptr_t>(__ehdr_start);
    auto end = reinterpret_cast<uintptr_t>(etext);
    auto* stack = reinterpret_cast<const uintptr_t*>(registers->rsp);
    // Not past the top of this thread's stack.
    uintptr_t top = registers->rsp + 0x10000;
    pthread_attr_t attributes;
    if (!pthread_getattr_np(pthread_self(), &attributes)) {
        void* base = nullptr;
        size_t size = 0;
        uintptr_t end_of_stack = 0;
        if (!pthread_attr_getstack(&attributes, &base, &size))
            end_of_stack = reinterpret_cast<uintptr_t>(base) + size;
        if (end_of_stack > registers->rsp && end_of_stack < top)
            top = end_of_stack;
    }
    for (int i = 0, found = 0; registers->rsp + (i + 1) * sizeof(uintptr_t) <= top && found < 48; ++i) {
        uintptr_t word = stack[i];
        if (word <= start || word >= end)
            continue;
        say(" 0x%lx", word);
        ++found;
    }
    (void)!write(2, "\n", 1);
    signal(number, SIG_DFL);
    raise(number);
}

// A sampling profiler for BROWSER_PROFILE=ROLE (browser, web or network): a thread interrupts the
// main thread every few milliseconds; the handler notes the instruction pointer and what on the top
// of the stack points into the code. Every ten seconds the most common addresses are printed
// (self time: "at"; the stack words, stale ones included, are "on stack").
constexpr size_t maximumSamples = 8192;
constexpr size_t wordsPerSample = 24;
uintptr_t s_samples[maximumSamples][wordsPerSample + 1];
std::atomic<size_t> s_taken { 0 };
pthread_t s_sampled;
uintptr_t s_stackTop;

void sample(int, siginfo_t*, void* context)
{
    size_t index = s_taken.load(std::memory_order_relaxed);
    if (index >= maximumSamples)
        return;
    auto* registers = &static_cast<ucontext_t*>(context)->uc_mcontext;
    auto start = reinterpret_cast<uintptr_t>(__ehdr_start);
    auto end = reinterpret_cast<uintptr_t>(etext);
    auto* row = s_samples[index];
    row[0] = registers->rip;
    auto* stack = reinterpret_cast<const uintptr_t*>(registers->rsp);
    size_t found = 0;
    for (size_t i = 0; registers->rsp + (i + 1) * sizeof(uintptr_t) <= s_stackTop && i < 1024 && found < wordsPerSample; ++i) {
        uintptr_t word = stack[i];
        if (word > start && word < end)
            row[1 + found++] = word;
    }
    for (; found < wordsPerSample; ++found)
        row[1 + found] = 0;
    s_taken.store(index + 1, std::memory_order_release);
}

void report(size_t count)
{
    std::map<uintptr_t, unsigned> at, onStack;
    for (size_t i = 0; i < count; ++i) {
        ++at[s_samples[i][0]];
        for (size_t w = 1; w <= wordsPerSample; ++w)
            if (s_samples[i][w])
                ++onStack[s_samples[i][w]];
    }
    auto print = [count](const char* title, std::map<uintptr_t, unsigned>& histogram, size_t lines) {
        std::vector<std::pair<unsigned, uintptr_t>> ordered;
        for (auto& [address, hits] : histogram)
            ordered.emplace_back(hits, address);
        std::sort(ordered.rbegin(), ordered.rend());
        fprintf(stderr, "profile %s (%zu samples):", title, count);
        for (size_t i = 0; i < ordered.size() && i < lines; ++i)
            fprintf(stderr, " %lx=%u", static_cast<unsigned long>(ordered[i].second), ordered[i].first);
        fprintf(stderr, "\n");
    };
    print("at", at, 40);
    print("on stack", onStack, 80);
}

void* sampler(void*)
{
    for (;;) {
        s_taken.store(0);
        timespec nap { 0, 2'000'000 };
        for (int i = 0; i < 3000; ++i) {
            pthread_kill(s_sampled, SIGUSR2);
            nanosleep(&nap, nullptr);
        }
        size_t count = s_taken.load(std::memory_order_acquire);
        // Stop the handler writing while this reads.
        s_taken.store(maximumSamples);
        fprintf(stderr, "profile main %lx\n", reinterpret_cast<unsigned long>(&main));
        report(count);
    }
    return nullptr;
}

} // namespace

void reportCrashes(const char* role)
{
    s_role = role;
    struct sigaction action { };
    action.sa_sigaction = crashed;
    action.sa_flags = SA_SIGINFO | SA_RESETHAND | SA_NODEFER;
    sigemptyset(&action.sa_mask);
    for (int number : { SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, SIGSEGV })
        sigaction(number, &action, nullptr);

    const char* profile = getenv("BROWSER_PROFILE");
    if (profile && !strcmp(profile, role)) {
        struct sigaction handler { };
        handler.sa_sigaction = sample;
        handler.sa_flags = SA_SIGINFO | SA_RESTART;
        sigemptyset(&handler.sa_mask);
        sigaction(SIGUSR2, &handler, nullptr);
        s_sampled = pthread_self();
        pthread_attr_t attributes;
        void* base = nullptr;
        size_t size = 0;
        if (!pthread_getattr_np(s_sampled, &attributes) && !pthread_attr_getstack(&attributes, &base, &size))
            s_stackTop = reinterpret_cast<uintptr_t>(base) + size;
        pthread_t thread;
        pthread_create(&thread, nullptr, sampler, nullptr);
        pthread_detach(thread);
    }
}

} // namespace Browser
