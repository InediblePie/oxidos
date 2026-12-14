/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "Crash.h"

#include <cstdint>
#include <cstdio>
#include <initializer_list>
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
}

} // namespace Browser
