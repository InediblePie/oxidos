/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "WebPreferences.h"

namespace WebKit {

// Pages are painted by the CPU into bitmaps: there is no compositor.
void WebPreferences::platformInitializeStore()
{
    setAcceleratedCompositingEnabled(false);
    setForceCompositingMode(false);
    setThreadedScrollingEnabled(false);
}

} // namespace WebKit
