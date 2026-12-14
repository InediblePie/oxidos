/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "PlatformPasteboard.h"

#include "Pasteboard.h"
#include <wtf/HashMap.h>
#include <wtf/NeverDestroyed.h>
#include <wtf/text/StringHash.h>
#include <wtf/text/WTFString.h>

// There is no system clipboard yet: what is copied stays in this process, by type. The process
// that serves the pages' pasteboard requests is the UI process, so copy and paste work between
// pages of one browser.

namespace WebCore {

static HashMap<String, String>& clipboard()
{
    static NeverDestroyed<HashMap<String, String>> contents;
    return contents;
}

static int64_t clipboardChangeCount;

PlatformPasteboard::PlatformPasteboard(const String&)
{
}

PlatformPasteboard::PlatformPasteboard()
{
}

void PlatformPasteboard::performAsDataOwner(DataOwnerType, NOESCAPE Function<void()>&& actions)
{
    actions();
}

int64_t PlatformPasteboard::changeCount() const
{
    return clipboardChangeCount;
}

void PlatformPasteboard::getTypes(Vector<String>& types) const
{
    for (auto& type : clipboard().keys())
        types.append(type);
}

String PlatformPasteboard::readString(size_t, const String& type) const
{
    return type.isEmpty() ? String() : clipboard().get(type);
}

void PlatformPasteboard::write(const PasteboardWebContent& content)
{
    clipboard().clear();
    clipboard().set("text/plain;charset=utf-8"_s, content.text);
    clipboard().set("text/html"_s, content.markup);
    ++clipboardChangeCount;
}

void PlatformPasteboard::write(const String& type, const String& string)
{
    if (type.isEmpty())
        return;
    clipboard().clear();
    clipboard().set(type, string);
    ++clipboardChangeCount;
}

Vector<String> PlatformPasteboard::typesSafeForDOMToReadAndWrite(const String&) const
{
    return { };
}

int64_t PlatformPasteboard::write(const PasteboardCustomData& customData, PasteboardDataLifetime)
{
    PasteboardWebContent contents;
    customData.forEachPlatformStringOrBuffer([&contents](auto& type, auto& stringOrBuffer) {
        if (std::holds_alternative<String>(stringOrBuffer)) {
            if (type.startsWith("text/plain"_s))
                contents.text = std::get<String>(stringOrBuffer);
            else if (type == "text/html"_s)
                contents.markup = std::get<String>(stringOrBuffer);
        }
    });
    if (!contents.text.isNull() || !contents.markup.isNull())
        write(contents);
    return clipboardChangeCount;
}

int64_t PlatformPasteboard::write(const Vector<PasteboardCustomData>& data, PasteboardDataLifetime lifetime)
{
    if (data.size() != 1)
        return clipboardChangeCount;
    return write(data[0], lifetime);
}

} // namespace WebCore
