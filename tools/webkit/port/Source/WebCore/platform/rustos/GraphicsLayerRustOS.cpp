/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"

#include "GraphicsLayer.h"

// There is no compositor: pages are painted as a whole on the CPU, with accelerated compositing
// off in the settings. What WebCore still makes layers for (page overlays) gets one that only
// remembers its place in the tree.

namespace WebCore {

class GraphicsLayerRustOS final : public GraphicsLayer {
public:
    GraphicsLayerRustOS(Type type, GraphicsLayerClient& client)
        : GraphicsLayer(type, client)
    {
    }

    ~GraphicsLayerRustOS() final
    {
        willBeDestroyed();
    }

private:
    void setNeedsDisplay() final { }
    void setNeedsDisplayInRect(const FloatRect&, ShouldClipToLayer) final { }
};

Ref<GraphicsLayer> GraphicsLayer::create(GraphicsLayerFactory*, GraphicsLayerClient& client, Type type)
{
    return adoptRef(*new GraphicsLayerRustOS(type, client));
}

} // namespace WebCore
