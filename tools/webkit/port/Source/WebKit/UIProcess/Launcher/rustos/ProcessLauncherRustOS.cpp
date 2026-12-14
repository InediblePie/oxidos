/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "ProcessLauncher.h"

#include "IPCUtilities.h"
#include <signal.h>
#include <spawn.h>
#include <sys/socket.h>
#include <unistd.h>
#include <wtf/RunLoop.h>

extern "C" char** environ;

namespace WebKit {

// The web and network processes are this program again (`Browser::runChildProcess`), with
// their end of the connection inherited under its own number. Both ends are close-on-exec, so
// that a process started at the same time does not get them.
void ProcessLauncher::launchProcess()
{
    ASCIILiteral role;
    switch (m_launchOptions.processType) {
    case ProcessType::Web:
        role = "--webkit-web"_s;
        break;
    case ProcessType::Network:
        role = "--webkit-network"_s;
        break;
    }

    IPC::SocketPair socketPair = IPC::createPlatformConnection(SOCK_SEQPACKET);

    std::array<char, 4096> path { };
    ssize_t length = readlink("/proc/self/exe", path.data(), path.size() - 1);
    RELEASE_ASSERT(length > 0);

    auto identifier = makeString(m_launchOptions.processIdentifier.toUInt64()).utf8();
    auto descriptor = makeString(socketPair.client.value()).utf8();
    char* argv[] = {
        path.data(),
        const_cast<char*>(role.characters()),
        const_cast<char*>(identifier.data()),
        const_cast<char*>(descriptor.data()),
        nullptr
    };

    // dup2 of a descriptor onto itself clears close-on-exec in the child.
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, socketPair.client.value(), socketPair.client.value());

    pid_t pid = 0;
    int error = posix_spawn(&pid, path.data(), &actions, nullptr, argv, environ);
    posix_spawn_file_actions_destroy(&actions);
    if (error) {
        WTFLogAlways("Failed to start a %s process: error %d", role.characters(), error);
        // No connection: WebKit reports the process as having failed.
        RunLoop::mainSingleton().dispatch([protectedThis = Ref { *this }] {
            protectedThis->didFinishLaunchingProcess(0, { });
        });
        return;
    }

    // The child has its copy: with ours gone, the connection ends when the child does.
    socketPair.client = { };

    RunLoop::mainSingleton().dispatch([protectedThis = Ref { *this }, pid, serverIdentifier = WTF::move(socketPair.server)] mutable {
        protectedThis->didFinishLaunchingProcess(pid, IPC::Connection::Identifier { WTF::move(serverIdentifier) });
    });
}

void ProcessLauncher::terminateProcess()
{
    if (!m_processID)
        return;
    kill(m_processID, SIGKILL);
}

void ProcessLauncher::platformInvalidate()
{
    m_processID = 0;
}

} // namespace WebKit
