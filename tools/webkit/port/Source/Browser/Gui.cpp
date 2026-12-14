/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "Gui.h"

#include <arpa/inet.h>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>

namespace Gui {

// Longest message.
static constexpr uint32_t maximum = 1024 * 1024;

bool Connection::open(std::string& error)
{
    std::string address, cookie;
    const char* display = getenv("GUI_DISPLAY");
    const char* secret = getenv("GUI_COOKIE");
    if (display && secret) {
        address = display;
        cookie = secret;
    } else {
        // Not started by the desktop (a login over the network): root may read where it is.
        char first[64] = { }, second[128] = { };
        FILE* file = fopen("/run/gui.display", "r");
        if (!file || fscanf(file, "%63s %127s", first, second) != 2) {
            if (file)
                fclose(file);
            error = "no GUI is running (start one with startgui)";
            return false;
        }
        fclose(file);
        address = first;
        cookie = second;
    }

    auto colon = address.rfind(':');
    sockaddr_in server { };
    server.sin_family = AF_INET;
    if (colon == std::string::npos || inet_pton(AF_INET, address.substr(0, colon).c_str(), &server.sin_addr) != 1) {
        error = "bad GUI address " + address;
        return false;
    }
    server.sin_port = htons(atoi(address.c_str() + colon + 1));

    // Neither the connection nor the secret is for the processes that show web content.
    unsetenv("GUI_COOKIE");
    unsetenv("GUI_DISPLAY");

    m_socket = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (m_socket < 0 || connect(m_socket, reinterpret_cast<sockaddr*>(&server), sizeof server)) {
        error = std::string("cannot connect to the GUI: ") + strerror(errno);
        return false;
    }
    Message hello(ToServer::Hello);
    send(hello.text(cookie));
    return true;
}

void Connection::send(Message& message)
{
    auto& data = message.finish();
    size_t sent = 0;
    while (sent < data.size()) {
        ssize_t n = write(m_socket, data.data() + sent, data.size() - sent);
        if (n <= 0) {
            if (n < 0 && errno == EINTR)
                continue;
            // The reader sees that the server is gone.
            return;
        }
        sent += n;
    }
}

static bool readExactly(int descriptor, void* buffer, size_t length)
{
    auto* at = static_cast<char*>(buffer);
    while (length) {
        ssize_t n = read(descriptor, at, length);
        if (n <= 0) {
            if (n < 0 && errno == EINTR)
                continue;
            return false;
        }
        at += n;
        length -= n;
    }
    return true;
}

bool Connection::receive(Event& event)
{
    uint8_t header[4];
    if (!readExactly(m_socket, header, sizeof header))
        return false;
    uint32_t length = header[0] | header[1] << 8 | header[2] << 16 | static_cast<uint32_t>(header[3]) << 24;
    if (!length || length > maximum)
        return false;
    std::string body(length, 0);
    if (!readExactly(m_socket, body.data(), length))
        return false;
    event = { static_cast<FromServer>(body[0]), body.substr(1) };
    return true;
}

} // namespace Gui
