/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "WebsiteDataStore.h"

#include "UnifiedOriginStorageLevel.h"

#include <stdlib.h>
#include <wtf/FileSystem.h>

namespace WebKit {

void WebsiteDataStore::platformInitialize()
{
}

void WebsiteDataStore::platformDestroy()
{
}

static String homeDirectory()
{
    const char* home = getenv("HOME");
    return home && *home ? String::fromUTF8(home) : "/tmp"_s;
}

static String directory(const String& base, ASCIILiteral defaultBase, const String& name, bool create)
{
    auto parent = base.isNull() ? FileSystem::pathByAppendingComponent(homeDirectory(), defaultBase) : base;
    auto path = FileSystem::pathByAppendingComponent(parent, name);
    if (create)
        FileSystem::makeAllDirectories(path);
    return path;
}

String WebsiteDataStore::cacheDirectoryFileSystemRepresentation(const String& directoryName, const String& baseCacheDirectory, ShouldCreateDirectory create)
{
    return directory(baseCacheDirectory, ".cache/browser"_s, directoryName, create == ShouldCreateDirectory::Yes);
}

String WebsiteDataStore::websiteDataDirectoryFileSystemRepresentation(const String& directoryName, const String& baseDataDirectory, ShouldCreateDirectory create)
{
    return directory(baseDataDirectory, ".local/share/browser"_s, directoryName, create == ShouldCreateDirectory::Yes);
}

UnifiedOriginStorageLevel WebsiteDataStore::defaultUnifiedOriginStorageLevel()
{
    return UnifiedOriginStorageLevel::Standard;
}

} // namespace WebKit
