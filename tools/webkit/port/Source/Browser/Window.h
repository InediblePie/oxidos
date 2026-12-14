/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#pragma once

#include <string>

namespace Browser {

// Opens a window on the desktop showing `url`, and runs until it is closed. Returns the exit
// status.
int runWindow(const std::string& url);

// What the address bar makes of what was typed: an address, a file, or a search.
std::string addressFromInput(const std::string&);

} // namespace Browser
