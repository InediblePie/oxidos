/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "Privileges.h"

#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

namespace Browser {

namespace {

// Below the accounts people get (from 1000), and in no group with anyone.
constexpr uid_t browserUser = 900;
constexpr gid_t browserGroup = 900;
// Where its cookies, site storage and cache are.
const char browserHome[] = "/var/browser";

bool fail(const char* what)
{
    fprintf(stderr, "browser: cannot give up root: %s: %s\n", what, strerror(errno));
    return false;
}

void reap(int)
{
    int saved = errno;
    while (waitpid(-1, nullptr, WNOHANG) > 0) { }
    errno = saved;
}

} // namespace

bool leaveRoot()
{
    if (geteuid())
        return true;
    // /var belongs to root, so nobody else can put something in the home's place.
    // (/var/lib is closed to everyone but root.)
    mkdir("/var", 0755);
    if (mkdir(browserHome, 0700) && errno != EEXIST)
        return fail(browserHome);
    if (chown(browserHome, browserUser, browserGroup) || chmod(browserHome, 0700))
        return fail(browserHome);

    // A terminal the browser was started from is not for web content to read.
    int null = open("/dev/null", O_RDONLY);
    if (null < 0 || dup2(null, 0) < 0)
        return fail("/dev/null");
    if (null)
        close(null);

    // The group first: afterwards there is no right to change it.
    if (setgid(browserGroup) || setuid(browserUser) || !getuid() || !geteuid())
        return fail("setuid");

    setenv("HOME", browserHome, 1);
    setenv("USER", "browser", 1);
    setenv("LOGNAME", "browser", 1);
    unsetenv("XDG_CACHE_HOME");
    unsetenv("XDG_CONFIG_HOME");
    unsetenv("XDG_DATA_HOME");
    if (chdir(browserHome))
        return fail(browserHome);
    return true;
}

void reapChildren()
{
    struct sigaction action { };
    action.sa_handler = reap;
    action.sa_flags = SA_RESTART;
    sigemptyset(&action.sa_mask);
    sigaction(SIGCHLD, &action, nullptr);
}

} // namespace Browser
