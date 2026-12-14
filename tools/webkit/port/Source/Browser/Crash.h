/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#pragma once

namespace Browser {

// Has a crash of this process print where it happened. `role` names the process.
void reportCrashes(const char* role);

} // namespace Browser
