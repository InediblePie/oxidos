/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "BrowserView.h"

#include "APINavigation.h"
#include "APINavigationAction.h"
#include "APINavigationClient.h"
#include "APIPageConfiguration.h"
#include "APIProcessPoolConfiguration.h"
#include "DrawingAreaProxyCoordinatedGraphics.h"
#include "NativeWebKeyboardEvent.h"
#include "NativeWebMouseEvent.h"
#include "NativeWebWheelEvent.h"
#include "NetworkProcessMain.h"
#include "SessionState.h"
#include "WebBackForwardCache.h"
#include "WebBackForwardList.h"
#include "WebFramePolicyListenerProxy.h"
#include "WebKit2Initialize.h"
#include "WebPageProxy.h"
#include "WebPreferences.h"
#include "WebProcessMain.h"
#include "WebProcessPool.h"
#include "WebViewRustOS.h"
#include <WebCore/Cursor.h>
#include <WebCore/GraphicsContextCairo.h>
#include <WebCore/Region.h>
#include <WebCore/ResourceError.h>
#include <WebCore/ResourceRequest.h>
#include <WebCore/Scrollbar.h>
#include <WebCore/SharedBuffer.h>
#include <WebCore/WindowsKeyboardCodes.h>
#include <cairo.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "APIContentWorld.h"
#include "APIUIClient.h"
#include "APIUserStyleSheet.h"
#include "WebUserContentControllerProxy.h"
#include <WebCore/UserStyleSheet.h>
#include <wtf/MainThread.h>
#include <wtf/RunLoop.h>
#include <wtf/TZoneMallocInlines.h>
#include <wtf/text/CString.h>
#include <wtf/text/MakeString.h>
#include <wtf/text/StringBuilder.h>

namespace WebKit {
using namespace WebCore;

static WebProcessPool& sharedProcessPool()
{
    static NeverDestroyed<Ref<WebProcessPool>> pool = [] {
        auto configuration = API::ProcessPoolConfiguration::create();
        return WebProcessPool::create(configuration);
    }();
    return pool.get();
}

static String escapeForHTML(const String& text)
{
    StringBuilder result;
    for (auto character : StringView(text).codeUnits()) {
        if (character == '<')
            result.append("&lt;"_s);
        else if (character == '>')
            result.append("&gt;"_s);
        else if (character == '&')
            result.append("&amp;"_s);
        else
            result.append(character);
    }
    return result.toString();
}

class NavigationClientRustOS final : public API::NavigationClient {
public:
    explicit NavigationClientRustOS(WebViewRustOS& view)
        : m_view(view)
    {
    }

private:
    void decidePolicyForNavigationAction(WebPageProxy& page, Ref<API::NavigationAction>&& action, Ref<WebFramePolicyListenerProxy>&& listener) final
    {
        // What would open a new window is opened as a tab.
        if (!action->targetFrame()) {
            listener->ignore();
            m_view.client().openInNewTab(std::string(action->request().url().string().utf8().data()));
            return;
        }
        listener->use();
    }

    void didFinishNavigation(WebPageProxy&, API::Navigation*, API::Object*) final
    {
        m_view.client().loadFinished({ });
    }

    void didFailProvisionalNavigationWithError(WebPageProxy& page, FrameInfoData&& frame, API::Navigation*, const WTF::URL& url, const ResourceError& error, API::Object*) final
    {
        if (!frame.isMainFrame || error.isCancellation())
            return;
        auto message = error.localizedDescription();
        auto html = makeString("<!doctype html><meta charset=utf-8><title>Cannot load page</title>"
            "<body style='font-family: sans-serif; margin: 40px; color: #333'><h2>This page cannot be loaded</h2><p>"_s,
            escapeForHTML(url.string()), "<p><b>"_s, escapeForHTML(message), "</b>"_s).utf8();
        page.loadAlternateHTML(DataSegment::create(Vector<uint8_t> { byteCast<uint8_t>(html.span()) }), "UTF-8"_s, WTF::URL { url }, WTF::URL { url }, nullptr);
        m_view.client().loadFinished(std::string(message.utf8().data()));
    }

    bool processDidTerminate(WebPageProxy&, ProcessTerminationReason) final
    {
        m_view.client().stateChanged();
        m_view.client().loadFinished("the page's process ended unexpectedly");
        m_view.client().processEnded();
        return true;
    }

    WebViewRustOS& m_view; // outlives the page, which owns this
};

Ref<WebViewRustOS> WebViewRustOS::create(Browser::Client& client, IntSize size)
{
    Ref view = adoptRef(*new WebViewRustOS(client, size));
    view->initialize();
    return view;
}

WebViewRustOS::WebViewRustOS(Browser::Client& client, IntSize size)
    : m_client(client)
    , m_pageClient(makeUniqueWithoutRefCountedCheck<PageClientImpl>(*this))
    , m_viewState { ActivityState::WindowIsActive, ActivityState::IsFocused, ActivityState::IsVisible, ActivityState::IsInWindow }
    , m_viewSize(size)
{
}

// A tab that is closed ends its page: the process behind it, its sound, its timers.
WebViewRustOS::~WebViewRustOS()
{
    if (!m_page)
        return;
    m_page->pageLoadState().removeObserver(*this);
    m_page->setNavigationClient(makeUniqueRef<API::NavigationClient>());
    m_page->setUIClient(makeUnique<API::UIClient>());
    m_page->close();
}

// The window's frame, which pages read as outerWidth and outerHeight: zero tells a page that it
// has no window at all. The view is what is known of the window here.
class UIClientRustOS final : public API::UIClient {
    WTF_MAKE_TZONE_ALLOCATED_INLINE(UIClientRustOS);
public:
    explicit UIClientRustOS(WebViewRustOS& view)
        : m_view(view)
    {
    }

private:
    void windowFrame(WebPageProxy&, Function<void(WebCore::FloatRect)>&& completionHandler) final
    {
        completionHandler({ { }, WebCore::FloatSize(m_view.viewSize()) });
    }

    // A link with a target, `window.open`: a tab. The page that asked gets no handle on it.
    void createNewPage(WebPageProxy&, Ref<API::PageConfiguration>&&, Ref<API::NavigationAction>&& action, CompletionHandler<void(RefPtr<WebPageProxy>&&)>&& completionHandler) final
    {
        auto url = action->request().url();
        m_view.client().openInNewTab(url.isEmpty() ? std::string() : std::string(url.string().utf8().data()));
        completionHandler(nullptr);
    }

    WebViewRustOS& m_view;
};

// Where a site's styling costs far more here than the site can know. Painting is done by the
// processor: a CSS filter is computed again every time something over it changes.
static void addSiteStyles(WebUserContentControllerProxy& controller)
{
    // YouTube lays a blurred copy of the thumbnail under the player, out of sight behind the
    // video, and blurring it took nine tenths of the time of painting each frame. In full screen
    // its "ambient mode" glow (#cinematics: a blurred canvas twice the size of the screen) did the
    // same: 160 ms of every frame, a video at 5 frames a second instead of 30.
    WebCore::UserStyleSheet sheet { ".player-container-background-image { visibility: hidden !important; } #cinematics, #cinematics-container { display: none !important; }"_s,
        WTF::URL { "rustos:site-styles"_s }, { "*://*.youtube.com/*"_s } };
    controller.addUserStyleSheet(API::UserStyleSheet::create(WTF::move(sheet), API::ContentWorld::pageContentWorldSingleton()).get());
}

void WebViewRustOS::initialize()
{
    auto configuration = API::PageConfiguration::create();
    configuration->setProcessPool(&sharedProcessPool());
    // Off unless a port says so: players ask for it on a button.
    configuration->preferences().setFullScreenEnabled(true);
    // For debugging pages: their console on the browser's error output.
    if (getenv("BROWSER_CONSOLE"))
        configuration->preferences().setLogsPageMessagesToSystemConsoleEnabled(true);
    m_page = sharedProcessPool().createWebPage(*m_pageClient, WTF::move(configuration));
    m_page->setNavigationClient(makeUniqueRef<NavigationClientRustOS>(*this));
    m_page->setUIClient(makeUnique<UIClientRustOS>(*this));
    m_page->pageLoadState().addObserver(*this);

    auto& pageConfiguration = m_page->configuration();
    addSiteStyles(pageConfiguration.userContentController());
    m_page->initializeWebPage(pageConfiguration.openedSite(), pageConfiguration.initialSandboxFlags(), pageConfiguration.initialReferrerPolicy());
    if (auto* drawingArea = m_page->drawingArea())
        drawingArea->setSize(m_viewSize);
}

void WebViewRustOS::setViewSize(IntSize size)
{
    if (size == m_viewSize || size.isEmpty())
        return;
    m_viewSize = size;
    if (auto* drawingArea = m_page->drawingArea())
        drawingArea->setSize(size);
}

void WebViewRustOS::setViewState(OptionSet<ActivityState> state)
{
    auto changed = m_viewState ^ state;
    m_viewState = state;
    if (changed)
        m_page->activityStateDidChange(changed);
}

// The window is what changes size; the page is told when it has it.
void WebViewRustOS::setFullScreen(bool fullScreen)
{
    if (fullScreen == m_fullScreen)
        return;
    m_fullScreen = fullScreen;
    m_client.fullScreenChanged(fullScreen);
}

void WebViewRustOS::enterFullScreen(CompletionHandler<void(bool)>&& completionHandler)
{
    setFullScreen(true);
    completionHandler(true);
}

void WebViewRustOS::exitFullScreen(CompletionHandler<void()>&& completionHandler)
{
    setFullScreen(false);
    completionHandler();
}

void WebViewRustOS::setViewNeedsDisplay(const Region& region)
{
    for (auto& rect : region.rects())
        m_client.needsDisplay(rect.x(), rect.y(), rect.width(), rect.height());
}

void WebViewRustOS::setCursor(const WebCore::Cursor& cursor)
{
    switch (cursor.type()) {
    case WebCore::Cursor::Type::Hand:
        m_client.cursorChanged(Browser::Cursor::Hand);
        break;
    case WebCore::Cursor::Type::IBeam:
        m_client.cursorChanged(Browser::Cursor::Text);
        break;
    default:
        m_client.cursorChanged(Browser::Cursor::Arrow);
        break;
    }
}

} // namespace WebKit

namespace Browser {
using namespace WebKit;
using namespace WebCore;

static OptionSet<WebEventModifier> toModifiers(unsigned modifiers)
{
    OptionSet<WebEventModifier> result;
    if (modifiers & ShiftModifier)
        result.add(WebEventModifier::ShiftKey);
    if (modifiers & ControlModifier)
        result.add(WebEventModifier::ControlKey);
    if (modifiers & AltModifier)
        result.add(WebEventModifier::AltKey);
    return result;
}

// The DOM's `key` of a key that types nothing (or a control character).
static String keyName(int code)
{
    switch (code) {
    case VK_BACK:
        return "Backspace"_s;
    case VK_TAB:
        return "Tab"_s;
    case VK_RETURN:
        return "Enter"_s;
    case VK_ESCAPE:
        return "Escape"_s;
    case VK_DELETE:
        return "Delete"_s;
    case VK_INSERT:
        return "Insert"_s;
    case VK_LEFT:
        return "ArrowLeft"_s;
    case VK_RIGHT:
        return "ArrowRight"_s;
    case VK_UP:
        return "ArrowUp"_s;
    case VK_DOWN:
        return "ArrowDown"_s;
    case VK_HOME:
        return "Home"_s;
    case VK_END:
        return "End"_s;
    case VK_PRIOR:
        return "PageUp"_s;
    case VK_NEXT:
        return "PageDown"_s;
    default:
        return "Unidentified"_s;
    }
}

// The old DOM `keyIdentifier`, which WebCore still reads for some keys.
static String keyIdentifier(int code)
{
    switch (code) {
    case VK_RETURN:
        return "Enter"_s;
    case VK_LEFT:
        return "Left"_s;
    case VK_RIGHT:
        return "Right"_s;
    case VK_UP:
        return "Up"_s;
    case VK_DOWN:
        return "Down"_s;
    case VK_HOME:
        return "Home"_s;
    case VK_END:
        return "End"_s;
    case VK_PRIOR:
        return "PageUp"_s;
    case VK_NEXT:
        return "PageDown"_s;
    default:
        return makeString("U+"_s, hex(code, 4));
    }
}

static String keyCodeName(int code)
{
    if (code >= 'A' && code <= 'Z')
        return makeString("Key"_s, static_cast<char>(code));
    if (code >= '0' && code <= '9')
        return makeString("Digit"_s, static_cast<char>(code));
    if (code == VK_SPACE)
        return "Space"_s;
    return keyName(code);
}

struct SessionSavedState final : SavedState {
    SessionState session;
};

class ViewRustOS final : public View {
public:
    ViewRustOS(Client& client, int width, int height)
        : m_view(WebViewRustOS::create(client, { width, height }))
    {
    }

private:
    WebPageProxy& page() const { return *m_view->page(); }

    void resize(int width, int height) final { m_view->setViewSize({ width, height }); }

    void setFocused(bool focused) final
    {
        auto state = m_view->viewState();
        state.set(ActivityState::IsFocused, focused);
        state.set(ActivityState::WindowIsActive, focused);
        m_view->setViewState(state);
    }

    void setBackdropBlack(bool black) final { m_backdropBlack = black; }

    void setVisible(bool visible) final
    {
        auto state = m_view->viewState();
        state.set(ActivityState::IsVisible, visible);
        m_view->setViewState(state);
    }

    void paint(cairo_t* context, int x, int y, int width, int height) final
    {
        IntRect rect { x, y, width, height };
        Region unpainted;
        if (auto* drawingArea = page().drawingArea())
            downcast<DrawingAreaProxyCoordinatedGraphics>(drawingArea)->paint(context, rect, unpainted);
        else
            unpainted.unite(rect);

        double level = m_backdropBlack ? 0 : 1;
        cairo_set_source_rgb(context, level, level, level);
        for (auto& missing : unpainted.rects()) {
            cairo_rectangle(context, missing.x(), missing.y(), missing.width(), missing.height());
            cairo_fill(context);
        }
    }

    void load(const std::string& url) final
    {
        page().loadRequest(ResourceRequest { WTF::URL { String::fromUTF8(url.c_str()) } });
    }

    void loadHTML(const std::string& html) final
    {
        page().loadData(SharedBuffer::create(byteCast<uint8_t>(std::span { html.data(), html.size() })), "text/html"_s, "UTF-8"_s, "about:blank"_s);
    }

    void goBack() final { page().goBack(); }
    void goForward() final { page().goForward(); }
    void reload() final { page().reload({ }); }
    void stop() final { page().stopLoading(); }

    State state() const final
    {
        auto& loadState = page().pageLoadState();
        State state;
        state.title = loadState.title().utf8().data();
        state.url = loadState.activeURL().string().utf8().data();
        state.loading = loadState.isLoading();
        state.canGoBack = loadState.canGoBack();
        state.canGoForward = loadState.canGoForward();
        state.progress = loadState.estimatedProgress();
        return state;
    }

    void mouse(MouseType type, MouseButton button, unsigned buttons, int x, int y, int clickCount, unsigned modifiers) final
    {
        auto eventType = type == MouseType::Down ? WebEventType::MouseDown : type == MouseType::Up ? WebEventType::MouseUp : WebEventType::MouseMove;
        auto webButton = WebMouseEventButton::None;
        if (button == MouseButton::Left)
            webButton = WebMouseEventButton::Left;
        else if (button == MouseButton::Middle)
            webButton = WebMouseEventButton::Middle;
        else if (button == MouseButton::Right)
            webButton = WebMouseEventButton::Right;
        DoublePoint position(x, y);
        WebMouseEvent event({ eventType, toModifiers(modifiers), MonotonicTime::now() }, webButton, buttons, position, position, 0, 0, 0, clickCount, 0, WebEventInputSource::UserDriven);
        page().handleMouseEvent(NativeWebMouseEvent(event));
    }

    void wheel(int x, int y, float deltaX, float deltaY) final
    {
        // WebKit's deltas point the other way: positive scrolls towards the start.
        FloatSize delta(-deltaX, -deltaY);
        FloatSize ticks(delta.width() / Scrollbar::pixelsPerLineStep(), delta.height() / Scrollbar::pixelsPerLineStep());
        IntPoint position(x, y);
        WebWheelEvent event({ WebEventType::Wheel, { }, MonotonicTime::now() }, position, position, delta, ticks, WebWheelEvent::Granularity::ScrollByPixelWheelEvent);
        page().handleNativeWheelEvent(NativeWebWheelEvent(event));
    }

    void key(const Key& key) final
    {
        StringBuilder typed;
        if (key.character)
            typed.append(static_cast<char32_t>(key.character));
        String text = typed.toString();
        String name = key.character >= ' ' && key.character != 0x7f ? text : keyName(key.code);
        auto identifier = keyIdentifier(key.code);
        auto code = keyCodeName(key.code);
        bool system = key.modifiers & AltModifier;
        for (auto type : { WebEventType::KeyDown, WebEventType::KeyUp }) {
            WebKeyboardEvent event({ type, toModifiers(key.modifiers), MonotonicTime::now() }, text, text, name, code, identifier, key.code, key.code, key.character, false, false, system);
            page().handleKeyboardEvent(NativeWebKeyboardEvent(event));
        }
    }

    void exitFullScreen() final
    {
        if (auto* manager = page().fullScreenManager())
            manager->requestExitFullScreen();
    }

    bool isPlayingAudio() const final { return page().isPlayingAudio(); }

    std::unique_ptr<SavedState> save() const final
    {
        auto saved = std::make_unique<SessionSavedState>();
        saved->session = page().sessionState();
        auto url = saved->session.provisionalURL;
        if (url.isEmpty()) {
            if (RefPtr item = page().backForwardList().currentItem())
                url = WTF::URL { item->url() };
        }
        saved->url = url.string().utf8().data();
        return saved;
    }

    void restore(std::unique_ptr<SavedState> saved) final
    {
        auto& session = static_cast<SessionSavedState&>(*saved).session;
        page().restoreFromSessionState(WTF::move(session), true);
    }

    const Ref<WebViewRustOS> m_view;
    bool m_backdropBlack { false };
};

std::unique_ptr<View> View::create(Client& client, int width, int height)
{
    return std::make_unique<ViewRustOS>(client, width, height);
}

int runChildProcess(int argc, char** argv)
{
    // ProcessLauncherRustOS builds this command line.
    if (argc != 4)
        return -1;
    bool web = !strcmp(argv[1], "--webkit-web");
    if (!web && strcmp(argv[1], "--webkit-network"))
        return -1;
    // A page's process is what to end first when memory runs out: the browser keeps the tab and
    // can load it again, which it cannot do for itself or for the network process.
    if (web) {
        int file = open("/dev/oom", O_WRONLY);
        if (file >= 0) {
            [[maybe_unused]] auto written = write(file, "first", 5);
            close(file);
        }
    }
    char* arguments[] = { argv[0], argv[2], argv[3], nullptr };
    return web ? WebProcessMain(3, arguments) : NetworkProcessMain(3, arguments);
}

void releaseCachedMemory()
{
    sharedProcessPool().backForwardCache().clear();
}

void initialize()
{
    InitializeWebKit2();
}

void run()
{
    RunLoop::run();
}

void quit()
{
    RunLoop::mainSingleton().stop();
}

void callOnMain(std::function<void()> function)
{
    callOnMainThread([function = std::move(function)] {
        function();
    });
}

void callOnMainAfter(double seconds, std::function<void()> function)
{
    RunLoop::mainSingleton().dispatchAfter(Seconds(seconds), [function = std::move(function)] {
        function();
    });
}

} // namespace Browser
