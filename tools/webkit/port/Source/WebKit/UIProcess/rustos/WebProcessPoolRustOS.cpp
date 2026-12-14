/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "WebProcessPool.h"

#include "WebProcessCreationParameters.h"

namespace WebKit {

void WebProcessPool::platformInitialize(NeedsGlobalStaticInitialization)
{
}

void WebProcessPool::platformInitializeNetworkProcess(NetworkProcessCreationParameters&)
{
}

void WebProcessPool::platformInitializeWebProcess(const WebProcessProxy&, WebProcessCreationParameters&)
{
}

void WebProcessPool::platformInvalidateContext()
{
}

void WebProcessPool::platformResolvePathsForSandboxExtensions()
{
}

} // namespace WebKit
