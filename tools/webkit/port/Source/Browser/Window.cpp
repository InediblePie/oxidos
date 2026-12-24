/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 *
 * The window: a toolbar (back, forward, reload, the address) above the page. It is drawn
 * straight into whichever of the two surfaces shared with the desktop is not on the screen.
 */

#include "Window.h"

#include "BrowserView.h"
#include "Gui.h"
#include "Keys.h"
#include "Privileges.h"
#include <algorithm>
#include <cairo.h>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <memory>
#include <sys/mman.h>
#include <thread>
#include <unistd.h>
#include <vector>

namespace Browser {

// The default search engine, DuckDuckGo: what is typed in the address bar and is not an address
// is appended, escaped. This is its page without scripts (the same one the start page's form
// asks), which is light enough for a processor that paints everything itself.
static const char* const searchAddress = "https://duckduckgo.com/html/?q=";

std::string addressFromInput(const std::string& input)
{
    auto first = input.find_first_not_of(' ');
    if (first == std::string::npos)
        return { };
    auto text = input.substr(first, input.find_last_not_of(' ') - first + 1);
    if (text.find("://") != std::string::npos || !text.compare(0, 6, "about:") || !text.compare(0, 5, "data:"))
        return text;
    if (text[0] == '/')
        return "file://" + text;
    auto host = text.substr(0, text.find('/'));
    bool address = text.find(' ') == std::string::npos && (host.find('.') != std::string::npos || !host.compare(0, 9, "localhost"));
    if (address) {
        // A numbered address or this machine rarely has a certificate: everything else is https.
        auto name = host.substr(0, host.find(':'));
        bool local = name == "localhost" || name.find_first_not_of("0123456789.") == std::string::npos;
        return (local ? "http://" : "https://") + text;
    }

    std::string search = searchAddress;
    for (unsigned char c : text) {
        if (isalnum(c) || c == '-' || c == '.' || c == '_')
            search += c;
        else {
            char escaped[4];
            snprintf(escaped, sizeof escaped, "%%%02X", c);
            search += escaped;
        }
    }
    return search;
}

namespace {

// The top of the window: a strip of tabs above the toolbar (back, forward, reload, the address).
constexpr int tabsHeight = 34;
constexpr int barHeight = 44;
constexpr int buttonSize = 32;
constexpr int buttonStep = 36;
constexpr int addressLeft = 8 + 3 * buttonStep + 4;
constexpr int tabLimit = 20;
constexpr int tabMaxWidth = 220;
constexpr int tabMinWidth = 48;
constexpr int tabCloseSize = 18;
constexpr int newTabSize = 28;
constexpr unsigned stripColour = 0x151821;
constexpr unsigned barColour = 0x1E222E;

// What a tab with nothing in it shows (and a new window without an address): a search box for
// the default engine.
const char* const startPage = R"(<!doctype html><meta charset=utf-8><title>New Tab</title>
<style>
body { margin: 0; background: #1e222e; color: #e6e9f2; font-family: sans-serif; }
main { display: flex; flex-direction: column; align-items: center; padding-top: 24vh; }
h1 { font-weight: normal; font-size: 30px; margin: 0 0 26px; }
form { display: flex; width: 560px; max-width: 86vw; }
input { flex: 1; min-width: 0; font-size: 18px; padding: 12px 16px; color: #e6e9f2; background: #171a24;
  border: 1px solid #3d455c; border-radius: 10px 0 0 10px; outline: none; }
input:focus { border-color: #6c9bff; }
button { font-size: 16px; padding: 0 22px; color: #fff; background: #4b7bec; border: 0; border-radius: 0 10px 10px 0; }
p { color: #939bb3; margin-top: 22px; font-size: 14px; }
</style>
<main><h1>Search the web</h1>
<form action="https://duckduckgo.com/html/" method="get"><input name="q" placeholder="Search DuckDuckGo"><button>Search</button></form>
<p>Search with DuckDuckGo, or type an address in the bar above.</p></main>
)";
constexpr double fontSize = 15;
// The pointer's buttons, as the desktop numbers them.
constexpr uint32_t leftButton = 0;
constexpr uint32_t rightButton = 1;

void colour(cairo_t* context, uint32_t rgb)
{
    cairo_set_source_rgb(context, ((rgb >> 16) & 0xFF) / 255.0, ((rgb >> 8) & 0xFF) / 255.0, (rgb & 0xFF) / 255.0);
}

void roundedRectangle(cairo_t* context, double x, double y, double width, double height, double radius)
{
    constexpr double quarter = M_PI / 2;
    cairo_new_sub_path(context);
    cairo_arc(context, x + width - radius, y + radius, radius, -quarter, 0);
    cairo_arc(context, x + width - radius, y + height - radius, radius, 0, quarter);
    cairo_arc(context, x + radius, y + height - radius, radius, quarter, 2 * quarter);
    cairo_arc(context, x + radius, y + radius, radius, 2 * quarter, 3 * quarter);
    cairo_close_path(context);
}

// The end of the UTF-8 character before `at`.
size_t previousCharacter(const std::string& text, size_t at)
{
    if (!at)
        return 0;
    do {
        --at;
    } while (at && (text[at] & 0xC0) == 0x80);
    return at;
}

size_t nextCharacter(const std::string& text, size_t at)
{
    if (at >= text.size())
        return text.size();
    do {
        ++at;
    } while (at < text.size() && (text[at] & 0xC0) == 0x80);
    return at;
}

void appendUTF8(std::string& out, char32_t c)
{
    if (c < 0x80)
        out += static_cast<char>(c);
    else if (c < 0x800) {
        out += static_cast<char>(0xC0 | c >> 6);
        out += static_cast<char>(0x80 | (c & 0x3F));
    } else if (c < 0x10000) {
        out += static_cast<char>(0xE0 | c >> 12);
        out += static_cast<char>(0x80 | ((c >> 6) & 0x3F));
        out += static_cast<char>(0x80 | (c & 0x3F));
    } else {
        out += static_cast<char>(0xF0 | c >> 18);
        out += static_cast<char>(0x80 | ((c >> 12) & 0x3F));
        out += static_cast<char>(0x80 | ((c >> 6) & 0x3F));
        out += static_cast<char>(0x80 | (c & 0x3F));
    }
}

class Window final {
public:
    bool connect()
    {
        std::string error;
        if (!m_gui.open(error)) {
            fprintf(stderr, "browser: %s\n", error.c_str());
            return false;
        }
        return true;
    }

    int run(const std::string& url)
    {
        createWindow();
        addTab(url, true);
        checkMemory();
        if (url.empty()) {
            m_editing = true;
            m_selected = true;
        }

        std::thread([this] {
            Gui::Event event { };
            while (m_gui.receive(event))
                callOnMain([this, event] { handle(event); });
            // The desktop is gone.
            _exit(0);
        }).detach();

        Browser::run();
        return 0;
    }

private:
    // One page and what the window knows of it. It is the page's client: its callbacks say
    // which tab they are about.
    class Tab final : public Client, public std::enable_shared_from_this<Tab> {
    public:
        explicit Tab(Window& window)
            : m_window(window)
        {
        }
        // The page's process goes with the view; callbacks that come meanwhile are dropped.
        ~Tab()
        {
            m_closed = true;
            view.reset();
        }

        // Null while the tab is unloaded; `saved` then has what is needed to load it again.
        std::unique_ptr<View> view;
        std::unique_ptr<SavedState> saved;
        State state;
        // When it last was on the screen.
        std::chrono::steady_clock::time_point left;
        // Its page's process ended while it was on the screen.
        bool ended { false };

    private:
        void needsDisplay(int, int, int, int) final
        {
            if (!m_closed)
                m_window.tabNeedsDisplay(*this);
        }
        void stateChanged() final
        {
            if (m_closed || !view)
                return;
            auto next = view->state();
            // The engine forgets the address of a page whose process went; the tab does not.
            if (next.url.empty() && !next.loading) {
                next.url = state.url;
                next.title = state.title;
            }
            if (next.loading)
                ended = false;
            state = next;
            m_window.tabChanged(*this);
        }
        void fullScreenChanged(bool fullScreen) final
        {
            if (!m_closed)
                m_window.tabFullScreen(*this, fullScreen);
        }
        void openInNewTab(const std::string& url) final
        {
            if (!m_closed)
                m_window.openLater(url);
        }

        void processEnded() final
        {
            if (m_closed)
                return;
            callOnMain([this, weak = weak_from_this()] {
                if (auto tab = weak.lock())
                    m_window.pageEnded(*tab);
            });
        }

        Window& m_window;
        bool m_closed { false };
    };

    struct Surface {
        void* pixels { nullptr };
        size_t bytes { 0 };
        cairo_surface_t* cairo { nullptr };
    };

    void createWindow()
    {
        int x = INT32_MIN, y = INT32_MIN;
        // `startgui` can say where a program's first window goes.
        if (const char* position = getenv("GUI_POSITION")) {
            int values[4];
            if (sscanf(position, "%d,%d,%d,%d", &values[0], &values[1], &values[2], &values[3]) == 4) {
                x = values[0];
                y = values[1];
                m_width = values[2];
                m_height = values[3];
            }
        }
        Gui::Message create(Gui::ToServer::Create);
        // The icon is `gui::Icon::Web`.
        create.u32(m_width).u32(m_height).flag(true).u32(x).u32(y).u32(31).text("Web Browser");
        m_gui.send(create);
    }

    void handle(Gui::Event event)
    {
        switch (event.kind) {
        case Gui::FromServer::Configure:
            configure(event);
            break;
        case Gui::FromServer::Presented:
            if (event.u32() == m_serial) {
                if (m_waiting)
                    m_statistics.waiting += std::chrono::steady_clock::now() - m_committed;
                m_waiting = false;
                draw();
            }
            break;
        case Gui::FromServer::Motion: {
            int x = event.i32(), y = event.i32();
            motion(x, y);
            break;
        }
        case Gui::FromServer::Button: {
            uint32_t button = event.u32();
            bool down = event.flag();
            int x = event.i32(), y = event.i32();
            press(button, down, x, y);
            break;
        }
        case Gui::FromServer::Scroll:
            // A notch of the wheel.
            view().wheel(m_pointerX, m_pointerY - toolbar(), 0, event.i32() * 100.0f);
            break;
        case Gui::FromServer::Key:
            for (auto& key : Keys::parse(event.rest()))
                keyPressed(key);
            break;
        case Gui::FromServer::Focus:
            m_focused = event.flag();
            view().setFocused(m_focused);
            break;
        case Gui::FromServer::Clipboard:
            if (m_editing)
                insert(event.rest());
            break;
        case Gui::FromServer::Close:
            _exit(0);
        default:
            break;
        }
    }

    void configure(Gui::Event& event)
    {
        uint32_t serial = event.u32();
        int width = event.u32(), height = event.u32();
        int stride = event.u32();
        uint64_t keys[2] = { event.u64(), event.u64() };
        for (auto& surface : m_surfaces) {
            if (surface.cairo)
                cairo_surface_destroy(surface.cairo);
            if (surface.pixels)
                munmap(surface.pixels, surface.bytes);
            surface = { };
        }
        for (int i = 0; i < 2; ++i) {
            int file = open("/dev/gpubuf", O_RDWR);
            size_t bytes = (static_cast<size_t>(stride) * height + 4095) & ~static_cast<size_t>(4095);
            if (file < 0 || write(file, &keys[i], sizeof keys[i]) != sizeof keys[i]) {
                perror("browser: /dev/gpubuf");
                _exit(1);
            }
            void* pixels = mmap(nullptr, bytes, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
            close(file);
            if (pixels == MAP_FAILED) {
                perror("browser: cannot map the window");
                _exit(1);
            }
            auto* cairo = cairo_image_surface_create_for_data(static_cast<unsigned char*>(pixels), CAIRO_FORMAT_ARGB32, width, height, stride);
            m_surfaces[i] = { pixels, bytes, cairo };
        }
        m_serial = serial;
        m_width = width;
        m_height = height;
        m_front = 1;
        m_waiting = false;
        m_drawn = false;
        resizeTabs();
        scheduleDraw();
    }

    int pageHeight() const { return m_height > toolbar() ? m_height - toolbar() : 1; }

    void resizeTabs()
    {
        for (auto& tab : m_tabs) {
            if (tab->view)
                tab->view->resize(m_width, pageHeight());
        }
    }

    // Takes the active tab off the screen.
    void leaveTab()
    {
        view().setFocused(false);
        view().setVisible(false);
        active().left = std::chrono::steady_clock::now();
    }

    // Puts the active tab on the screen, loading it again if it was unloaded.
    void enterTab()
    {
        Tab& tab = active();
        if (!tab.view) {
            tab.view = View::create(tab, m_width, pageHeight());
            auto saved = std::move(tab.saved);
            if (!saved || saved->url.empty() || saved->url == "about:blank")
                tab.view->loadHTML(startPage);
            else
                tab.view->restore(std::move(saved));
        }
        view().setVisible(true);
        view().setFocused(m_focused);
        m_editing = false;
    }

    // Ends a hidden tab's page and keeps what brings it back.
    void unload(Tab& tab)
    {
        if (!tab.view || &tab == &active())
            return;
        tab.saved = tab.view->save();
        tab.view.reset();
        tab.state.loading = false;
        tab.ended = false;
        scheduleDraw();
    }

    void pageEnded(Tab& tab)
    {
        if (&tab != &active()) {
            unload(tab);
            return;
        }
        // Not loaded again by itself: a page that ran the machine out of memory would again.
        tab.ended = true;
        scheduleDraw();
    }

    // With little memory left, the tab that was left longest ago is unloaded: one at a time, so
    // that what it held is counted before the next. A tab that is playing goes last.
    void checkMemory()
    {
        callOnMainAfter(1, [this] { checkMemory(); });
        long total = 0, available = 0;
        if (!readMemory(total, available))
            return;
        static const char* wanted = getenv("BROWSER_LOW_MEMORY_MIB");
        long low = wanted ? atol(wanted) * 1024 : std::clamp(total / 8, 192L * 1024, 1024L * 1024);
        if (available >= low)
            return;
        releaseCachedMemory();
        auto now = std::chrono::steady_clock::now();
        Tab* oldest = nullptr;
        bool oldestPlays = false;
        for (auto& tab : m_tabs) {
            if (!tab->view || tab.get() == &active())
                continue;
            // One just left is likely to be gone back to: it stays unless memory is really short.
            if (available >= low / 2 && now - tab->left < std::chrono::seconds(10))
                continue;
            bool plays = tab->view->isPlayingAudio();
            if (!oldest || std::make_pair(plays, tab->left) < std::make_pair(oldestPlays, oldest->left)) {
                oldest = tab.get();
                oldestPlays = plays;
            }
        }
        if (oldest) {
            fprintf(stderr, "browser: %ld MiB of memory left, unloading a tab (%s)\n", available / 1024, oldest->state.url.c_str());
            unload(*oldest);
        }
    }

    // In KiB: all of memory, and what can still be had (free, and cached disk blocks that need
    // not be written out first).
    static bool readMemory(long& total, long& available)
    {
        FILE* file = fopen("/sys/mem", "r");
        if (!file)
            return false;
        char line[128], name[64];
        long value = 0, free = -1, cached = 0, dirty = 0;
        while (fgets(line, sizeof line, file)) {
            if (sscanf(line, "%63s %ld", name, &value) != 2)
                continue;
            if (!strcmp(name, "total_kib"))
                total = value;
            else if (!strcmp(name, "free_kib"))
                free = value;
            else if (!strcmp(name, "block_cache_kib"))
                cached = value;
            else if (!strcmp(name, "block_cache_dirty_kib"))
                dirty = value;
        }
        fclose(file);
        available = free + std::max(cached - dirty, 0L);
        return total > 0 && free >= 0;
    }

    View& view() { return *m_tabs[m_active]->view; }
    Tab& active() { return *m_tabs[m_active]; }

    // Opens a tab after the active one, and shows it. An empty address is the start page.
    // False if there are too many.
    bool addTab(const std::string& url, bool atEnd = false)
    {
        if (m_tabs.size() >= static_cast<size_t>(tabLimit))
            return false;
        if (!m_tabs.empty())
            leaveTab();
        auto tab = std::make_shared<Tab>(*this);
        auto* raw = tab.get();
        size_t at = m_tabs.empty() || atEnd ? m_tabs.size() : m_active + 1;
        m_tabs.insert(m_tabs.begin() + at, std::move(tab));
        m_active = at;
        raw->view = View::create(*raw, m_width, pageHeight());
        if (url.empty())
            raw->view->loadHTML(startPage);
        else
            raw->view->load(url);
        raw->view->setVisible(true);
        raw->view->setFocused(m_focused);
        raw->state = raw->view->state();
        m_editing = false;
        showActive();
        return true;
    }

    // The window follows the active tab: its title, its address, its page.
    void showActive()
    {
        m_state = active().state;
        auto title = m_state.title.empty() ? std::string("Web Browser") : m_state.title + " - Web Browser";
        if (title != m_title) {
            m_title = title;
            Gui::Message message(Gui::ToServer::Title);
            m_gui.send(message.text(title));
        }
        scheduleDraw();
    }

    void selectTab(size_t index)
    {
        if (index >= m_tabs.size() || index == m_active || m_fullScreen)
            return;
        leaveTab();
        m_active = index;
        enterTab();
        showActive();
    }

    void closeTab(size_t index)
    {
        if (index >= m_tabs.size() || m_fullScreen)
            return;
        // The last tab closes the browser.
        if (m_tabs.size() == 1)
            _exit(0);
        std::shared_ptr<Tab> closing = std::move(m_tabs[index]);
        m_tabs.erase(m_tabs.begin() + index);
        // What was beside it takes its place.
        if (index < m_active)
            --m_active;
        else if (index == m_active) {
            m_active = std::min(index, m_tabs.size() - 1);
            enterTab();
        }
        showActive();
        // Let whatever is running in the tab's callbacks finish before the page goes.
        callOnMain([closing] { });
    }

    void newTab()
    {
        if (m_fullScreen || !addTab({ }, true))
            return;
        m_editing = true;
        m_selected = true;
        m_address.clear();
        m_cursor = 0;
    }

    void openLater(const std::string& url)
    {
        callOnMain([this, url] {
            if (!m_fullScreen)
                addTab(url);
        });
    }

    void tabNeedsDisplay(Tab& tab)
    {
        if (&tab == &active())
            scheduleDraw();
    }

    void tabChanged(Tab& tab)
    {
        if (&tab == &active())
            showActive();
        else
            scheduleDraw();
    }

    void tabFullScreen(Tab& tab, bool fullScreen)
    {
        // A page in the background has no business with the screen.
        if (&tab == &active())
            fullScreenChanged(fullScreen);
    }

    // Draws once everything that has happened by now is taken in.
    void scheduleDraw()
    {
        m_dirty = true;
        if (m_scheduled)
            return;
        m_scheduled = true;
        callOnMain([this] {
            m_scheduled = false;
            draw();
        });
    }

    // Draws what has changed into the buffer that is not on show, and commits it as soon as the
    // desktop has presented the last one. The drawing can be done while the desktop is still
    // busy with the last commit: that buffer is the only one it reads.
    void draw()
    {
        if (!m_surfaces[0].cairo)
            return;
        if (m_dirty)
            render();
        if (m_drawn && !m_waiting)
            commit();
    }

    void render()
    {
        m_rendering = std::chrono::steady_clock::now();
        auto* context = cairo_create(m_surfaces[1 - m_front].cairo);
        cairo_save(context);
        cairo_translate(context, 0, toolbar());
        cairo_rectangle(context, 0, 0, m_width, m_height - toolbar());
        cairo_clip(context);
        view().paint(context, 0, 0, m_width, m_height - toolbar());
        if (active().ended)
            drawEnded(context);
        cairo_restore(context);
        if (!m_fullScreen) {
            drawTabs(context);
            drawToolbar(context);
        }
        cairo_destroy(context);
        cairo_surface_flush(m_surfaces[1 - m_front].cairo);
        m_dirty = false;
        m_drawn = true;
    }

    // Over the page area of a tab whose process is gone.
    void drawEnded(cairo_t* context)
    {
        colour(context, barColour);
        cairo_rectangle(context, 0, 0, m_width, m_height - toolbar());
        cairo_fill(context);
        selectFont(context);
        colour(context, 0xE6E9F2);
        cairo_move_to(context, 40, 60);
        cairo_show_text(context, "This page's process ended, perhaps for lack of memory.");
        colour(context, 0x939BB3);
        cairo_move_to(context, 40, 88);
        cairo_show_text(context, "Press reload to load it again.");
    }

    void commit()
    {
        int buffer = 1 - m_front;
        Gui::Message message(Gui::ToServer::Commit);
        m_gui.send(message.u32(m_serial).u32(buffer));
        m_front = buffer;
        m_waiting = true;
        m_drawn = false;
        report(m_rendering);
    }

    // With BROWSER_MEDIA_STATS=1, a line to the console every five seconds (docs/BROWSER.md).
    void report(std::chrono::steady_clock::time_point started)
    {
        static const bool wanted = getenv("BROWSER_MEDIA_STATS");
        m_committed = std::chrono::steady_clock::now();
        if (!wanted)
            return;
        ++m_statistics.draws;
        m_statistics.drawing += m_committed - started;
        if (m_statistics.last.time_since_epoch().count())
            m_statistics.longest = std::max(m_statistics.longest, started - m_statistics.last);
        m_statistics.last = m_committed;
        std::chrono::duration<double> period = m_committed - m_statistics.since;
        if (period.count() < 5)
            return;
        auto each = [this](std::chrono::steady_clock::duration total) {
            return std::chrono::duration<double, std::milli>(total).count() / m_statistics.draws;
        };
        fprintf(stderr, "window: %.1f drawn per second, %.1f ms drawing, %.1f ms until on the screen, longest wait for a draw %.0f ms\n",
            m_statistics.draws / period.count(), each(m_statistics.drawing), each(m_statistics.waiting),
            std::chrono::duration<double, std::milli>(m_statistics.longest).count());
        m_statistics = { m_committed };
    }

    void drawButton(cairo_t* context, int index, bool enabled)
    {
        double x = 8 + index * buttonStep, y = tabsHeight + (barHeight - buttonSize) / 2;
        if (enabled && m_pointerY >= y && m_pointerY < y + buttonSize && m_pointerX >= x && m_pointerX < x + buttonSize) {
            colour(context, 0x353C50);
            roundedRectangle(context, x, y, buttonSize, buttonSize, 6);
            cairo_fill(context);
        }
        colour(context, enabled ? 0xE6E9F2 : 0x5A6178);
        cairo_set_line_width(context, 2);
        double cx = x + buttonSize / 2, cy = y + buttonSize / 2;
        if (index < 2) {
            // An arrow to the left or to the right.
            double way = index ? 1 : -1;
            cairo_move_to(context, cx - 7 * way, cy);
            cairo_line_to(context, cx + 7 * way, cy);
            cairo_move_to(context, cx + 1 * way, cy - 6);
            cairo_line_to(context, cx + 7 * way, cy);
            cairo_line_to(context, cx + 1 * way, cy + 6);
        } else if (m_state.loading) {
            cairo_move_to(context, cx - 6, cy - 6);
            cairo_line_to(context, cx + 6, cy + 6);
            cairo_move_to(context, cx + 6, cy - 6);
            cairo_line_to(context, cx - 6, cy + 6);
        } else {
            cairo_arc(context, cx, cy, 7, 0.2, 2 * M_PI - 0.7);
            cairo_stroke(context);
            cairo_move_to(context, cx + 8, cy - 7);
            cairo_line_to(context, cx + 7, cy - 2);
            cairo_line_to(context, cx + 2, cy - 4);
        }
        cairo_stroke(context);
    }

    void selectFont(cairo_t* context)
    {
        cairo_select_font_face(context, "DejaVu Sans", CAIRO_FONT_SLANT_NORMAL, CAIRO_FONT_WEIGHT_NORMAL);
        cairo_set_font_size(context, fontSize);
    }

    double textWidth(cairo_t* context, const std::string& text)
    {
        cairo_text_extents_t extents;
        cairo_text_extents(context, text.c_str(), &extents);
        return extents.x_advance;
    }

    std::string displayedAddress() const
    {
        // The start page and a blank page have no address worth showing.
        return m_state.url == "about:blank" ? std::string() : m_state.url;
    }

    static std::string tabTitle(const Tab& tab)
    {
        if (!tab.state.title.empty())
            return tab.state.title;
        if (tab.state.url.empty() || tab.state.url == "about:blank")
            return tab.state.loading ? "Loading\xE2\x80\xA6" : "New Tab";
        return tab.state.url;
    }

    // The tabs share the strip: down to a minimum width, which is why there are at most `tabLimit`.
    int tabWidth() const
    {
        int room = m_width - 16 - newTabSize - 4;
        return std::clamp(room / static_cast<int>(m_tabs.size()), tabMinWidth, tabMaxWidth);
    }

    int tabLeft(size_t index) const { return 8 + static_cast<int>(index) * tabWidth(); }

    int tabAt(int x) const
    {
        if (x < 8)
            return -1;
        size_t index = (x - 8) / tabWidth();
        return index < m_tabs.size() ? static_cast<int>(index) : -1;
    }

    bool closeShown(size_t index) const { return index == m_active || tabWidth() >= 96; }

    int closeLeft(size_t index) const { return tabLeft(index) + tabWidth() - 2 - 6 - tabCloseSize; }

    bool onTabClose(size_t index, int x) const { return closeShown(index) && x >= closeLeft(index) - 2 && x < closeLeft(index) + tabCloseSize + 2; }

    int newTabLeft() const { return tabLeft(m_tabs.size()) + 4; }

    void drawTabs(cairo_t* context)
    {
        colour(context, stripColour);
        cairo_rectangle(context, 0, 0, m_width, tabsHeight);
        cairo_fill(context);

        cairo_save(context);
        cairo_rectangle(context, 0, 0, m_width, tabsHeight);
        cairo_clip(context);
        cairo_set_font_size(context, 13);
        cairo_select_font_face(context, "DejaVu Sans", CAIRO_FONT_SLANT_NORMAL, CAIRO_FONT_WEIGHT_NORMAL);
        bool overStrip = m_pointerY >= 0 && m_pointerY < tabsHeight;
        int hovered = overStrip ? tabAt(m_pointerX) : -1;
        for (size_t i = 0; i < m_tabs.size(); ++i) {
            const Tab& tab = *m_tabs[i];
            double x = tabLeft(i), width = tabWidth() - 2;
            bool selected = i == m_active;
            if (selected) {
                // Joins the toolbar below it.
                colour(context, barColour);
                roundedRectangle(context, x, 5, width, tabsHeight, 8);
                cairo_fill(context);
            } else if (static_cast<int>(i) == hovered) {
                colour(context, 0x1B1F2B);
                roundedRectangle(context, x, 5, width, tabsHeight - 8, 8);
                cairo_fill(context);
            }

            double textLeft = x + 12;
            if (tab.state.loading) {
                colour(context, 0x6C9BFF);
                cairo_arc(context, x + 14, 19, 3, 0, 2 * M_PI);
                cairo_fill(context);
                textLeft = x + 24;
            }
            double textRight = closeShown(i) ? closeLeft(i) - 2 : x + width - 8;
            if (textRight > textLeft) {
                cairo_save(context);
                cairo_rectangle(context, textLeft, 0, textRight - textLeft, tabsHeight);
                cairo_clip(context);
                // An unloaded tab is fainter.
                colour(context, selected ? 0xE6E9F2 : tab.view ? 0x939BB3 : 0x5F6780);
                cairo_move_to(context, textLeft, 23);
                cairo_show_text(context, tabTitle(tab).c_str());
                cairo_restore(context);
            }

            if (closeShown(i)) {
                double cx = closeLeft(i) + tabCloseSize / 2.0, cy = 19.5;
                if (overStrip && static_cast<int>(i) == hovered && onTabClose(i, m_pointerX)) {
                    colour(context, 0x353C50);
                    roundedRectangle(context, closeLeft(i), cy - tabCloseSize / 2.0, tabCloseSize, tabCloseSize, 5);
                    cairo_fill(context);
                }
                colour(context, 0xAEB5CB);
                cairo_set_line_width(context, 1.5);
                cairo_move_to(context, cx - 3.5, cy - 3.5);
                cairo_line_to(context, cx + 3.5, cy + 3.5);
                cairo_move_to(context, cx + 3.5, cy - 3.5);
                cairo_line_to(context, cx - 3.5, cy + 3.5);
                cairo_stroke(context);
            }
        }

        if (m_tabs.size() < static_cast<size_t>(tabLimit)) {
            double x = newTabLeft(), y = (tabsHeight - newTabSize) / 2.0 + 2;
            if (overStrip && m_pointerX >= x && m_pointerX < x + newTabSize) {
                colour(context, 0x232838);
                roundedRectangle(context, x, y, newTabSize, newTabSize, 7);
                cairo_fill(context);
            }
            colour(context, 0xAEB5CB);
            cairo_set_line_width(context, 1.5);
            double cx = x + newTabSize / 2.0, cy = y + newTabSize / 2.0;
            cairo_move_to(context, cx - 5, cy);
            cairo_line_to(context, cx + 5, cy);
            cairo_move_to(context, cx, cy - 5);
            cairo_line_to(context, cx, cy + 5);
            cairo_stroke(context);
        }
        cairo_restore(context);
    }

    void drawToolbar(cairo_t* context)
    {
        colour(context, barColour);
        cairo_rectangle(context, 0, tabsHeight, m_width, barHeight);
        cairo_fill(context);
        drawButton(context, 0, m_state.canGoBack);
        drawButton(context, 1, m_state.canGoForward);
        drawButton(context, 2, true);

        double x = addressLeft, width = m_width - addressLeft - 8, height = 30, y = tabsHeight + (barHeight - height) / 2;
        colour(context, 0x171A24);
        roundedRectangle(context, x, y, width, height, 8);
        cairo_fill_preserve(context);
        colour(context, m_editing ? 0x6C9BFF : 0x3D455C);
        cairo_set_line_width(context, 1);
        cairo_stroke(context);

        cairo_save(context);
        cairo_rectangle(context, x + 8, y, width - 16, height);
        cairo_clip(context);
        selectFont(context);
        const std::string text = m_editing ? m_address : displayedAddress();
        double left = x + 10, baseline = y + 20;
        if (m_editing) {
            // Keep the cursor in sight.
            double cursor = textWidth(context, text.substr(0, m_cursor));
            if (cursor > width - 24)
                left -= cursor - (width - 24);
            if (m_selected && !text.empty()) {
                colour(context, 0x2F4470);
                cairo_rectangle(context, left, y + 5, textWidth(context, text), 20);
                cairo_fill(context);
            }
            colour(context, 0xE6E9F2);
            cairo_rectangle(context, left + cursor, y + 6, 1, 18);
            cairo_fill(context);
        }
        if (text.empty() && m_editing) {
            colour(context, 0x939BB3);
            cairo_move_to(context, left + 4, baseline);
            cairo_show_text(context, "Search DuckDuckGo or type an address");
        } else {
            colour(context, m_editing ? 0xE6E9F2 : 0xC3C8D8);
            cairo_move_to(context, left, baseline);
            cairo_show_text(context, text.c_str());
        }
        cairo_restore(context);

        if (m_state.loading) {
            colour(context, 0x6C9BFF);
            cairo_rectangle(context, 0, toolbar() - 2, m_width * m_state.progress, 2);
            cairo_fill(context);
        }
    }

    void motion(int x, int y)
    {
        bool overToolbar = y < toolbar() || m_pointerY < toolbar();
        m_pointerX = x;
        m_pointerY = y;
        // A button held keeps the pointer with the page even over the toolbar.
        if (y >= toolbar() || m_buttons)
            view().mouse(MouseType::Move, heldButton(), m_buttons, x, y - toolbar(), 0, 0);
        if (overToolbar)
            scheduleDraw();
    }

    MouseButton heldButton() const
    {
        if (m_buttons & 1)
            return MouseButton::Left;
        if (m_buttons & 2)
            return MouseButton::Right;
        if (m_buttons & 4)
            return MouseButton::Middle;
        return MouseButton::None;
    }

    void press(uint32_t number, bool down, int x, int y)
    {
        m_pointerX = x;
        m_pointerY = y;
        auto button = number == leftButton ? MouseButton::Left : number == rightButton ? MouseButton::Right : MouseButton::Middle;
        unsigned bit = number == leftButton ? 1 : number == rightButton ? 2 : 4;

        if (y < toolbar() && !(m_buttons & bit)) {
            if (down)
                pressChrome(number, x, y);
            return;
        }
        if (down) {
            m_buttons |= bit;
            auto now = std::chrono::steady_clock::now();
            bool again = number == m_lastButton && now - m_lastPress < std::chrono::milliseconds(400) && std::abs(x - m_lastX) <= 4 && std::abs(y - m_lastY) <= 4;
            m_clicks = again ? m_clicks + 1 : 1;
            m_lastPress = now;
            m_lastButton = number;
            m_lastX = x;
            m_lastY = y;
            stopEditing();
        } else if (!(m_buttons & bit))
            return;
        else
            m_buttons &= ~bit;
        view().mouse(down ? MouseType::Down : MouseType::Up, button, m_buttons, x, y - toolbar(), m_clicks, 0);
    }

    void pressChrome(uint32_t number, int x, int y)
    {
        if (y < tabsHeight)
            pressTabs(number, x);
        else if (number == leftButton)
            pressToolbar(x);
    }

    void pressTabs(uint32_t number, int x)
    {
        if (number == rightButton)
            return;
        int index = tabAt(x);
        if (index >= 0) {
            // The middle button closes, as the cross does.
            if (number != leftButton || onTabClose(index, x))
                closeTab(index);
            else
                selectTab(index);
        } else if (number == leftButton && m_tabs.size() < static_cast<size_t>(tabLimit) && x >= newTabLeft() && x < newTabLeft() + newTabSize)
            newTab();
    }

    void pressToolbar(int x)
    {
        if (x >= addressLeft) {
            startEditing();
            return;
        }
        stopEditing();
        int index = (x - 8) / buttonStep;
        if (!index)
            view().goBack();
        else if (index == 1)
            view().goForward();
        else if (m_state.loading)
            view().stop();
        else
            view().reload();
    }

    void startEditing()
    {
        if (!m_editing) {
            m_editing = true;
            m_selected = true;
            m_address = displayedAddress();
            m_cursor = m_address.size();
        } else
            m_selected = false;
        scheduleDraw();
    }

    void stopEditing()
    {
        if (!m_editing)
            return;
        m_editing = false;
        scheduleDraw();
    }

    void insert(const std::string& text)
    {
        if (m_selected) {
            m_address.clear();
            m_cursor = 0;
            m_selected = false;
        }
        for (char c : text) {
            if (static_cast<unsigned char>(c) >= ' ') {
                m_address.insert(m_cursor, 1, c);
                ++m_cursor;
            }
        }
        scheduleDraw();
    }

    void keyPressed(const Key& key)
    {
        bool control = key.modifiers & ControlModifier;
        bool alt = key.modifiers & AltModifier;
        // The way out of a page's full screen, whatever the page does with the key.
        if (m_fullScreen && key.code == Keys::Escape) {
            view().exitFullScreen();
            return;
        }
        // There is no address bar to type in then.
        if (control && key.code == 'L' && m_fullScreen)
            return;
        if (control && key.code == 'L') {
            m_editing = false;
            startEditing();
            return;
        }
        if (control && key.code == 'R') {
            view().reload();
            return;
        }
        if (control && key.code == 'Q')
            _exit(0);
        // Tabs (not in a page's full screen, where the keys are the page's).
        if (!m_fullScreen) {
            size_t count = m_tabs.size();
            if (control && key.code == 'T') {
                newTab();
                return;
            }
            if (control && key.code == 'W') {
                closeTab(m_active);
                return;
            }
            if (control && (key.code == Keys::PageDown || key.code == Keys::PageUp)) {
                selectTab(key.code == Keys::PageDown ? (m_active + 1) % count : (m_active + count - 1) % count);
                return;
            }
            // Alt-1 to Alt-8 are the first eight tabs, Alt-9 the last.
            if (alt && key.code >= '1' && key.code <= '9') {
                size_t index = key.code == '9' ? count - 1 : key.code - '1';
                selectTab(index);
                return;
            }
        }
        if (alt && key.code == Keys::Left) {
            view().goBack();
            return;
        }
        if (alt && key.code == Keys::Right) {
            view().goForward();
            return;
        }
        if (!m_editing) {
            if (key.code == Keys::Escape && m_state.loading)
                view().stop();
            else
                view().key(key);
            return;
        }

        if (control) {
            if (key.code == 'A') {
                m_selected = true;
                m_cursor = m_address.size();
            } else if (key.code == 'U') {
                m_address.clear();
                m_cursor = 0;
            } else if (key.code == 'V') {
                Gui::Message ask(Gui::ToServer::GetClipboard);
                m_gui.send(ask);
            } else if (key.code == 'C') {
                Gui::Message copy(Gui::ToServer::SetClipboard);
                m_gui.send(copy.text(m_address));
            }
            scheduleDraw();
            return;
        }
        switch (key.code) {
        case Keys::Enter: {
            auto url = addressFromInput(m_address);
            m_editing = false;
            if (!url.empty())
                view().load(url);
            break;
        }
        case Keys::Escape:
            m_editing = false;
            break;
        case Keys::Backspace:
        case Keys::Delete:
            if (m_selected) {
                m_address.clear();
                m_cursor = 0;
            } else if (key.code == Keys::Backspace) {
                auto start = previousCharacter(m_address, m_cursor);
                m_address.erase(start, m_cursor - start);
                m_cursor = start;
            } else
                m_address.erase(m_cursor, nextCharacter(m_address, m_cursor) - m_cursor);
            m_selected = false;
            break;
        case Keys::Left:
            m_cursor = m_selected ? 0 : previousCharacter(m_address, m_cursor);
            m_selected = false;
            break;
        case Keys::Right:
            m_cursor = m_selected ? m_address.size() : nextCharacter(m_address, m_cursor);
            m_selected = false;
            break;
        case Keys::Home:
            m_cursor = 0;
            m_selected = false;
            break;
        case Keys::End:
            m_cursor = m_address.size();
            m_selected = false;
            break;
        default:
            if (key.character >= ' ') {
                std::string typed;
                appendUTF8(typed, key.character);
                insert(typed);
            }
            break;
        }
        scheduleDraw();
    }

    // The desktop answers with a new size; if the window already had the screen's, only the
    // toolbar's room changes.
    void fullScreenChanged(bool fullScreen)
    {
        m_fullScreen = fullScreen;
        view().setBackdropBlack(fullScreen);
        m_editing = false;
        Gui::Message message(Gui::ToServer::Fullscreen);
        m_gui.send(message.flag(fullScreen));
        resizeTabs();
        scheduleDraw();
    }

    int toolbar() const { return m_fullScreen ? 0 : tabsHeight + barHeight; }

    Gui::Connection m_gui;
    std::vector<std::shared_ptr<Tab>> m_tabs;
    size_t m_active { 0 };
    bool m_focused { true };
    State m_state;
    std::string m_title;

    struct Statistics {
        std::chrono::steady_clock::time_point since;
        unsigned draws { 0 };
        std::chrono::steady_clock::duration drawing { };
        std::chrono::steady_clock::duration waiting { };
        std::chrono::steady_clock::duration longest { };
        std::chrono::steady_clock::time_point last { };
    };
    Statistics m_statistics;
    std::chrono::steady_clock::time_point m_committed;
    Surface m_surfaces[2];
    uint32_t m_serial { 0 };
    int m_width { 1024 };
    int m_height { 680 };
    int m_front { 1 };
    bool m_waiting { false };
    bool m_dirty { false };
    // Something is drawn in the buffer that is not on show, and not committed yet.
    bool m_drawn { false };
    std::chrono::steady_clock::time_point m_rendering;
    bool m_scheduled { false };

    int m_pointerX { 0 };
    int m_pointerY { 0 };
    bool m_fullScreen { false };
    unsigned m_buttons { 0 };
    int m_clicks { 0 };
    uint32_t m_lastButton { 0 };
    int m_lastX { 0 };
    int m_lastY { 0 };
    std::chrono::steady_clock::time_point m_lastPress;

    bool m_editing { false };
    bool m_selected { false };
    std::string m_address;
    size_t m_cursor { 0 };
};

} // namespace

int runWindow(const std::string& url)
{
    static Window window;
    // The desktop's secret is read as whoever started the browser; then root is given up,
    // before the engine reads or writes anything.
    if (!window.connect() || !leaveRoot())
        return 1;
    initialize();
    return window.run(url);
}

} // namespace Browser
