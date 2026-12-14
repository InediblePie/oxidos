/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

/*
 * There is no compositor: the drawing area paints the page into bitmaps itself. This stands
 * in for the class its code names, and is never created.
 */

#pragma once

#include <WebCore/DisplayRefreshMonitor.h>
#include <WebCore/GraphicsLayerFactory.h>
#include <WebCore/PlatformScreen.h>
#include <wtf/CompletionHandler.h>

namespace WebCore {
class IntRect;
}

namespace WebKit {

class LayerTreeContext;
class WebPage;

class LayerTreeHost {
public:
    explicit LayerTreeHost(WebPage&) { }

    const LayerTreeContext& layerTreeContext() const { RELEASE_ASSERT_NOT_REACHED(); }
    void setLayerTreeStateIsFrozen(bool) { }
    void setRootCompositingLayer(WebCore::GraphicsLayer*) { }
    void setViewOverlayRootLayer(WebCore::GraphicsLayer*) { }
    void setNonCompositedContentsNeedDisplay() { }
    void setNonCompositedContentsNeedDisplay(const WebCore::IntRect&) { }
    void scrollNonCompositedContents(const WebCore::IntRect&) { }
    void scheduleRenderingUpdate() { }
    void updateRenderingWithForcedRepaint() { }
    void updateRenderingWithForcedRepaintAsync(CompletionHandler<void()>&& completionHandler) { completionHandler(); }
    void sizeDidChange() { }
    void pauseRendering() { }
    void resumeRendering() { }
    void backgroundColorDidChange() { }
    WebCore::GraphicsLayerFactory* graphicsLayerFactory() { return nullptr; }
    WebCore::PlatformDisplayID displayID() const { return 0; }
    RefPtr<WebCore::DisplayRefreshMonitor> createDisplayRefreshMonitor(WebCore::PlatformDisplayID) { return nullptr; }
#if ENABLE(DAMAGE_TRACKING)
    void resetDamageHistoryForTesting() { }
    void foreachRegionInDamageHistoryForTesting(Function<void(const WebCore::Region&)>&&) const { }
#endif
};

} // namespace WebKit
