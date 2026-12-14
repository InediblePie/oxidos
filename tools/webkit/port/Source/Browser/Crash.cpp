/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "Crash.h"

#include <cstdint>
#include <cstdio>
#include <initializer_list>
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
    // The top of the stack may be closer than this; a fault then ends the program, with what
    // was found already written.
    for (int i = 0, found = 0; i < 8192 && found < 48; ++i) {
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
