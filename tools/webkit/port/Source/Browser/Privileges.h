/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 */

#pragma once

namespace Browser {

// The desktop runs as root, and so would everything it starts. A browser shows what strangers
// send, so it runs as a user of its own: called once, in the window's process, before the
// engine starts its own processes (which then inherit the user). Does nothing for anyone but
// root. False if root could not be given up.
bool leaveRoot();

// Collects the engine's processes as they end.
void reapChildren();

} // namespace Browser
