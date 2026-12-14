/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "WebProcessMain.h"

#include "AuxiliaryProcessMain.h"
#include "WebProcess.h"

namespace WebKit {

class WebProcessMainRustOS final : public AuxiliaryProcessMainBase<WebProcess> {
};

int WebProcessMain(int argc, char** argv)
{
    return AuxiliaryProcessMain<WebProcessMainRustOS>(argc, argv);
}

} // namespace WebKit
