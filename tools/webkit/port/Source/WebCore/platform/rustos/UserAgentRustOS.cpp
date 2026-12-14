/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "UserAgent.h"

#include <wtf/NeverDestroyed.h>
#include <wtf/text/MakeString.h>

namespace WebCore {

// Sites choose what to send by this string, and one they do not know gets them wrong: say what
// the other WebKit ports on x86_64 say.
String standardUserAgent(const String& applicationName, const String& applicationVersion)
{
    static constexpr auto base = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"_s;
    if (applicationName.isEmpty())
        return base;
    if (applicationVersion.isEmpty())
        return makeString(base, ' ', applicationName);
    return makeString(base, ' ', applicationName, '/', applicationVersion);
}

// No site needs a different one yet: the null string keeps the page's own.
String standardUserAgentForURL(const URL&)
{
    return { };
}

} // namespace WebCore
