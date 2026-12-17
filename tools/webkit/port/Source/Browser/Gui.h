/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 *
 * The connection to the desktop, as `programs/std/lib/gui/src/proto.rs` defines it: one TCP
 * connection per window, a message being a little-endian length, a kind byte and the fields.
 */

#pragma once

#include <cstdint>
#include <string>
#include <vector>

namespace Gui {

enum class FromServer : uint8_t {
    Configure = 1,
    Presented = 2,
    Motion = 3,
    Button = 4,
    Scroll = 5,
    Leave = 6,
    Key = 7,
    Focus = 8,
    Close = 9,
    Done = 10,
    Clipboard = 11,
    Reload = 12,
};

enum class ToServer : uint8_t {
    Hello = 1,
    Create = 2,
    Commit = 3,
    Title = 4,
    SetClipboard = 8,
    GetClipboard = 9,
    Fullscreen = 11,
};

// Builds one message.
class Message {
public:
    explicit Message(ToServer kind)
        : m_data { 0, 0, 0, 0, static_cast<uint8_t>(kind) }
    {
    }

    Message& u32(uint32_t value)
    {
        for (int i = 0; i < 4; ++i)
            m_data.push_back(value >> (8 * i));
        return *this;
    }

    Message& flag(bool value)
    {
        m_data.push_back(value);
        return *this;
    }

    Message& text(const std::string& value)
    {
        m_data.insert(m_data.end(), value.begin(), value.end());
        return *this;
    }

    const std::vector<uint8_t>& finish()
    {
        uint32_t length = m_data.size() - 4;
        for (int i = 0; i < 4; ++i)
            m_data[i] = length >> (8 * i);
        return m_data;
    }

private:
    std::vector<uint8_t> m_data;
};

// A message from the server and a cursor over its fields. Reading past the end gives zeros.
struct Event {
    FromServer kind;
    std::string body;
    size_t at { 0 };

    uint32_t u32()
    {
        uint32_t value = 0;
        for (int i = 0; i < 4 && at < body.size(); ++i)
            value |= static_cast<uint32_t>(static_cast<uint8_t>(body[at++])) << (8 * i);
        return value;
    }
    int32_t i32() { return static_cast<int32_t>(u32()); }
    uint64_t u64()
    {
        uint64_t low = u32();
        return low | static_cast<uint64_t>(u32()) << 32;
    }
    bool flag() { return at < body.size() && body[at++]; }
    std::string rest() const { return body.substr(at < body.size() ? at : body.size()); }
};

class Connection {
public:
    // Connects and says hello; false with `error` set if no desktop is running.
    bool open(std::string& error);
    void send(Message&);
    // Blocks for the next message; false once the server is gone. One thread may receive
    // while another sends.
    bool receive(Event&);

private:
    int m_socket { -1 };
};

} // namespace Gui
