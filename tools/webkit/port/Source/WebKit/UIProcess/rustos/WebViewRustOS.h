/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#pragma once

#include "BrowserView.h"
#include "PageClientImpl.h"
#include "PageLoadState.h"
#include <WebCore/ActivityState.h>
#include <WebCore/IntSize.h>
#include <wtf/CompletionHandler.h>
#include <wtf/RefCounted.h>

namespace WebCore {
class Cursor;
class IntRect;
class Region;
}

namespace WebKit {

class WebPageProxy;

// One page shown in one window: what `PageClientImpl` talks to, and what implements
// `Browser::View`.
class WebViewRustOS final : public RefCounted<WebViewRustOS>, public PageLoadState::Observer {
public:
    static Ref<WebViewRustOS> create(Browser::Client&, WebCore::IntSize);
    ~WebViewRustOS();

    void ref() const final { RefCounted::ref(); }
    void deref() const final { RefCounted::deref(); }

    WebPageProxy* page() { return m_page.get(); }
    Browser::Client& client() { return m_client; }

    WebCore::IntSize viewSize() const { return m_viewSize; }
    void setViewSize(WebCore::IntSize);
    OptionSet<WebCore::ActivityState> viewState() const { return m_viewState; }
    void setViewState(OptionSet<WebCore::ActivityState>);

    void setViewNeedsDisplay(const WebCore::Region&);
    void setCursor(const WebCore::Cursor&);

    // Element full screen: what `PageClientImpl` is asked for.
    bool isFullScreen() const { return m_fullScreen; }
    void enterFullScreen(CompletionHandler<void(bool)>&&);
    void exitFullScreen(CompletionHandler<void()>&&);
    void beganEnterFullScreen(const WebCore::IntRect&, const WebCore::IntRect&, CompletionHandler<void(bool)>&& completionHandler) { completionHandler(true); }
    void beganExitFullScreen(const WebCore::IntRect&, const WebCore::IntRect&, CompletionHandler<void()>&& completionHandler) { completionHandler(); }
    void closeFullScreenManager() { setFullScreen(false); }

private:
    WebViewRustOS(Browser::Client&, WebCore::IntSize);
    void initialize();
    void setFullScreen(bool);

    // PageLoadState::Observer
    void willChangeIsLoading() final { }
    void didChangeIsLoading() final { m_client.stateChanged(); }
    void willChangeTitle() final { }
    void didChangeTitle() final { m_client.stateChanged(); }
    void willChangeActiveURL() final { }
    void didChangeActiveURL() final { m_client.stateChanged(); }
    void willChangeHasOnlySecureContent() final { }
    void didChangeHasOnlySecureContent() final { }
    void willChangeEstimatedProgress() final { }
    void didChangeEstimatedProgress() final { m_client.stateChanged(); }
    void willChangeCanGoBack() final { }
    void didChangeCanGoBack() final { m_client.stateChanged(); }
    void willChangeCanGoForward() final { }
    void didChangeCanGoForward() final { m_client.stateChanged(); }
    void willChangeNetworkRequestsInProgress() final { }
    void didChangeNetworkRequestsInProgress() final { }
    void willChangeCertificateInfo() final { }
    void didChangeCertificateInfo() final { }
    void willChangeWebProcessIsResponsive() final { }
    void didChangeWebProcessIsResponsive() final { }
    void didSwapWebProcesses() final { }

    Browser::Client& m_client;
    const std::unique_ptr<PageClientImpl> m_pageClient;
    RefPtr<WebPageProxy> m_page;
    OptionSet<WebCore::ActivityState> m_viewState;
    WebCore::IntSize m_viewSize;
    bool m_fullScreen { false };
};

} // namespace WebKit
