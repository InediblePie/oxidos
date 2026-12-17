/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * The screen, as pages see it (`screen.width` and `screen.height`): one, of the size that
 * /dev/gpu states (crates/gfxabi/src/proto.rs in rust_os).
 */

#include "config.h"
#include "PlatformScreen.h"

#include "DestinationColorSpace.h"
#include "FloatRect.h"
#include <fcntl.h>
#include <unistd.h>

namespace WebCore {

static FloatRect screenSize()
{
    static const FloatRect size = [] {
        // Where there is no such device, a size pages expect.
        FloatRect size { 0, 0, 1920, 1080 };
        int device = open("/dev/gpu", O_RDWR | O_CLOEXEC);
        if (device < 0)
            return size;
        uint32_t request = 1;
        uint32_t info[9] { };
        if (write(device, &request, sizeof(request)) == sizeof(request) && read(device, info, sizeof(info)) == sizeof(info) && info[0] && info[1])
            size = { 0, 0, static_cast<float>(info[0]), static_cast<float>(info[1]) };
        close(device);
        return size;
    }();
    return size;
}

int screenDepth(Widget*)
{
    return 24;
}

int screenDepthPerComponent(Widget*)
{
    return 8;
}

bool screenIsMonochrome(Widget*)
{
    return false;
}

bool screenHasInvertedColors()
{
    return false;
}

FloatRect screenRect(Widget*)
{
    return screenSize();
}

FloatRect screenAvailableRect(Widget*)
{
    return screenSize();
}

bool screenSupportsExtendedColor(Widget*)
{
    return false;
}

DestinationColorSpace screenColorSpace(Widget*)
{
    return DestinationColorSpace::SRGB();
}

} // namespace WebCore
