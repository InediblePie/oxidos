/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 *
 * The desktop sends what was typed as terminal input (characters and VT100 sequences); this
 * turns it back into keys, as `programs/std/lib/gui/src/keys.rs` does for other programs.
 */

#pragma once

#include "BrowserView.h"
#include <string>
#include <vector>

namespace Keys {

// Windows virtual key codes, which `Browser::Key` speaks.
enum : int {
    Backspace = 0x08,
    Tab = 0x09,
    Enter = 0x0D,
    Escape = 0x1B,
    Space = 0x20,
    PageUp = 0x21,
    PageDown = 0x22,
    End = 0x23,
    Home = 0x24,
    Left = 0x25,
    Up = 0x26,
    Right = 0x27,
    Down = 0x28,
    Insert = 0x2D,
    Delete = 0x2E,
};

inline int codeOfCharacter(char32_t c, unsigned& modifiers)
{
    if (c >= 'a' && c <= 'z')
        return c - 'a' + 'A';
    if (c >= 'A' && c <= 'Z') {
        modifiers |= Browser::ShiftModifier;
        return c;
    }
    if (c >= '0' && c <= '9')
        return c;
    if (c == ' ')
        return Space;
    static const char* const punctuation[] = { ";:", "=+", ",<", "-_", ".>", "/?", "`~" };
    static const char* const brackets[] = { "[{", "\\|", "]}", "'\"" };
    for (int i = 0; i < 7; ++i) {
        if (c == static_cast<char32_t>(punctuation[i][0]) || c == static_cast<char32_t>(punctuation[i][1]))
            return 0xBA + i;
    }
    for (int i = 0; i < 4; ++i) {
        if (c == static_cast<char32_t>(brackets[i][0]) || c == static_cast<char32_t>(brackets[i][1]))
            return 0xDB + i;
    }
    return 0;
}

// The keys in `bytes`, which hold whole sequences.
inline std::vector<Browser::Key> parse(const std::string& bytes)
{
    std::vector<Browser::Key> keys;
    size_t i = 0;
    unsigned held = 0;
    auto add = [&](int code, char32_t character, unsigned modifiers) {
        keys.push_back({ code, character, modifiers | held });
        held = 0;
    };
    while (i < bytes.size()) {
        unsigned char b = bytes[i];
        if (b == 0x1B) {
            if (i + 1 >= bytes.size()) {
                add(Escape, 0x1B, 0);
                break;
            }
            if (bytes[i + 1] == '[' && i + 2 < bytes.size()) {
                size_t end = i + 2;
                while (end < bytes.size() && !(bytes[end] >= 0x40 && bytes[end] <= 0x7E))
                    ++end;
                if (end >= bytes.size())
                    break;
                // `1;5A`, `3~` or `A`: the second number is 1 plus 1 for Shift and 4 for Ctrl.
                auto parameters = bytes.substr(i + 2, end - i - 2);
                auto separator = parameters.find(';');
                auto first = parameters.substr(0, separator);
                unsigned modifiers = 0;
                if (separator != std::string::npos && separator + 1 < parameters.size()) {
                    int bits = parameters[separator + 1] - '1';
                    if (bits > 0 && (bits & 1))
                        modifiers |= Browser::ShiftModifier;
                    if (bits > 0 && (bits & 4))
                        modifiers |= Browser::ControlModifier;
                }
                int code = 0;
                switch (bytes[end]) {
                case 'A': code = Up; break;
                case 'B': code = Down; break;
                case 'C': code = Right; break;
                case 'D': code = Left; break;
                case 'H': code = Home; break;
                case 'F': code = End; break;
                case '~':
                    code = first == "2" ? Insert : first == "3" ? Delete : first == "5" ? PageUp : first == "6" ? PageDown : 0;
                    break;
                }
                if (code)
                    add(code, 0, modifiers);
                i = end + 1;
                continue;
            }
            // Escape before a key is Alt held with it.
            held = Browser::AltModifier;
            ++i;
            continue;
        }
        if (b == '\r' || b == '\n')
            add(Enter, '\r', 0);
        else if (b == '\t')
            add(Tab, '\t', 0);
        else if (b == 0x08 || b == 0x7F)
            add(Backspace, '\b', 0);
        else if (b >= 1 && b <= 26)
            add('A' + b - 1, 0, Browser::ControlModifier);
        else if (b >= 0x20 && b < 0x80) {
            unsigned modifiers = 0;
            int code = codeOfCharacter(b, modifiers);
            add(code, b, modifiers);
        } else if (b >= 0xC0) {
            int length = b >= 0xF0 ? 4 : b >= 0xE0 ? 3 : 2;
            if (i + length > bytes.size())
                break;
            char32_t c = b & (0x7F >> length);
            for (int k = 1; k < length; ++k)
                c = (c << 6) | (bytes[i + k] & 0x3F);
            add(0, c, 0);
            i += length;
            continue;
        }
        ++i;
    }
    return keys;
}

} // namespace Keys
