/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

// renderpage IN.html OUT.png [WIDTH HEIGHT]: lay out and paint one HTML file with WebCore alone,
// its scripts run, nothing loaded from the network. The first test of the engine, as SVG images
// use it: a page with stub clients, fed through the document writer.

#include "config.h"

#include <JavaScriptCore/InitializeThreading.h>
#include <WebCore/CommonAtomStrings.h>
#include <WebCore/DocumentLoader.h>
#include <WebCore/DocumentPage.h>
#include <WebCore/DocumentView.h>
#include <WebCore/DocumentWriter.h>
#include <WebCore/EmptyClients.h>
#include <WebCore/FrameLoader.h>
#include <WebCore/GraphicsContextCairo.h>
#include <WebCore/LocalFrame.h>
#include <WebCore/LocalFrameInlines.h>
#include <WebCore/LoaderStrategy.h>
#include <WebCore/LocalFrameView.h>
#include <WebCore/MediaStrategy.h>
#include <WebCore/Page.h>
#include <WebCore/PageConfiguration.h>
#include <WebCore/PlatformStrategies.h>
#include <WebCore/ProcessWarming.h>
#include <WebCore/RefPtrCairo.h>
#include <WebCore/ResourceError.h>
#include <WebCore/ResourceRequest.h>
#include <WebCore/ResourceResponse.h>
#include <WebCore/Settings.h>
#include <WebCore/SubresourceLoader.h>
#include <cairo.h>
#include <cstdio>
#include <cstdlib>
#include <pal/SessionID.h>
#include <wtf/FileHandle.h>
#include <wtf/FileSystem.h>
#include <wtf/MainThread.h>
#include <wtf/RunLoop.h>

using namespace WebCore;

namespace {

// Nothing is loaded: every request for a subresource fails.
class NoLoading final : public LoaderStrategy {
    WTF_MAKE_TZONE_ALLOCATED_INLINE(NoLoading);
    WTF_OVERRIDE_DELETE_FOR_CHECKED_PTR(NoLoading);
private:
    void loadResource(LocalFrame&, CachedResource&, ResourceRequest&&, const ResourceLoaderOptions&, CompletionHandler<void(RefPtr<SubresourceLoader>&&)>&& completion) final { completion(nullptr); }
    void loadResourceSynchronously(FrameLoader&, ResourceLoaderIdentifier, const ResourceRequest&, ClientCredentialPolicy, const FetchOptions&, const HTTPHeaderMap&, ResourceError&, ResourceResponse&, Vector<uint8_t>&) final { }
    void pageLoadCompleted(Page&) final { }
    void browsingContextRemoved(LocalFrame&) final { }
    void remove(ResourceLoader*) final { }
    void setDefersLoading(ResourceLoader&, bool) final { }
    void crossOriginRedirectReceived(ResourceLoader*, const URL&) final { }
    void servePendingRequests(ResourceLoadPriority) final { }
    void suspendPendingRequests() final { }
    void resumePendingRequests() final { }
    void startPingLoad(LocalFrame&, ResourceRequest&, const HTTPHeaderMap&, const FetchOptions&, ContentSecurityPolicyImposition, PingLoadCompletionHandler&&) final { }
    void preconnectTo(FrameLoader&, ResourceRequest&&, StoredCredentialsPolicy, ShouldPreconnectAsFirstParty, PreconnectCompletionHandler&&) final { }
    void setCaptureExtraNetworkLoadMetricsEnabled(bool) final { }
    bool isOnLine() const final { return false; }
    void addOnlineStateChangeListener(Function<void(bool)>&&) final { }
    void isResourceLoadFinished(CachedResource&, CompletionHandler<void(bool)>&& completion) final { completion(true); }
    ResourceError cancelledError(const ResourceRequest&) const final { return { }; }
    ResourceError blockedError(const ResourceRequest&) const final { return { }; }
    bool isBlockedError(const ResourceError&) const final { return false; }
    ResourceError blockedByContentBlockerError(const ResourceRequest&) const final { return { }; }
    ResourceError cannotShowURLError(const ResourceRequest&) const final { return { }; }
    ResourceError interruptedForPolicyChangeError(const ResourceRequest&) const final { return { }; }
#if ENABLE(CONTENT_FILTERING)
    ResourceError blockedByContentFilterError(const ResourceRequest&) const final { return { }; }
#endif
    ResourceError cannotShowMIMETypeError(const ResourceResponse&) const final { return { }; }
    ResourceError fileDoesNotExistError(const ResourceResponse&) const final { return { }; }
    ResourceError httpsUpgradeRedirectLoopError(const ResourceRequest&) const final { return { }; }
    ResourceError httpNavigationWithHTTPSOnlyError(const ResourceRequest&) const final { return { }; }
    bool isHttpNavigationWithHTTPSOnlyError(const ResourceError&) const final { return false; }
    ResourceError pluginWillHandleLoadError(const ResourceResponse&) const final { return { }; }
};

class Strategies final : public PlatformStrategies {
    LoaderStrategy* createLoaderStrategy() final { return new NoLoading; }
    PasteboardStrategy* createPasteboardStrategy() final { return nullptr; }
    MediaStrategy* createMediaStrategy() final { return nullptr; }
    BlobRegistry* createBlobRegistry() final { return nullptr; }
#if ENABLE(DECLARATIVE_WEB_PUSH)
    PushStrategy* createPushStrategy() final { return nullptr; }
#endif
};

} // namespace

int main(int argc, char** argv)
{
    if (argc < 3) {
        fprintf(stderr, "usage: renderpage IN.html OUT.png [WIDTH HEIGHT]\n");
        return 2;
    }
    int width = argc > 3 ? atoi(argv[3]) : 800;
    int height = argc > 4 ? atoi(argv[4]) : 600;

    auto html = FileSystem::readEntireFile(String::fromUTF8(argv[1]));
    if (!html) {
        fprintf(stderr, "renderpage: cannot read %s\n", argv[1]);
        return 1;
    }

    JSC::initialize();
    WTF::initializeMainThread();
    ProcessWarming::initializeNames();
    static Strategies strategies;
    setPlatformStrategies(&strategies);

    auto configuration = pageConfigurationWithEmptyClients(std::nullopt, PAL::SessionID::defaultSessionID());
    std::get<PageConfiguration::LocalMainFrameCreationParameters>(configuration.mainFrameCreationParameters).effectiveSandboxFlags = { };
    Ref page = Page::create(WTF::move(configuration));
    page->settings().setScriptEnabled(true);
    page->settings().setAcceleratedCompositingEnabled(false);

    RefPtr frame = page->localMainFrame();
    frame->setView(LocalFrameView::create(*frame));
    frame->init();
    RefPtr view = frame->view();
    view->resize(IntSize(width, height));
    view->setCanHaveScrollbars(false);

    Ref loader = frame->loader();
    Ref documentLoader = *loader->activeDocumentLoader();
    documentLoader->writer().setMIMEType("text/html"_s);
    documentLoader->writer().setEncoding("utf-8"_s, DocumentWriter::IsEncodingUserChosen::No);
    documentLoader->writer().begin(URL { "about:blank"_str });
    documentLoader->writer().addData(SharedBuffer::create(WTF::move(*html)));
    documentLoader->writer().end();

    protect(frame->document())->updateLayoutIgnorePendingStylesheets();

    auto surface = adoptRef(cairo_image_surface_create(CAIRO_FORMAT_ARGB32, width, height));
    {
        GraphicsContextCairo context(surface.get());
        context.fillRect(FloatRect(0, 0, width, height), Color::white);
        view->paint(context, IntRect(0, 0, width, height));
    }
    if (cairo_surface_write_to_png(surface.get(), argv[2]) != CAIRO_STATUS_SUCCESS) {
        fprintf(stderr, "renderpage: cannot write %s\n", argv[2]);
        return 1;
    }

    auto title = frame->document()->title().utf8();
    printf("renderpage: %s, %dx%d, title \"%s\"\n", argv[2], width, height, title.data());
    // Nothing is torn down: the process ends.
    fflush(stdout);
    _exit(0);
}
