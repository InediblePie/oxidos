/*
 * The web browser of rust_os (docs/BROWSER.md), under the BSD 2-clause license.
 *
 *     browser [ADDRESS]
 *     browser --screenshot ADDRESS FILE.png [WIDTH HEIGHT]
 *
 * opens a window on the desktop, or loads a page without one and saves a picture of it.
 */

#include "BrowserView.h"
#include "Crash.h"
#include "Window.h"

#include <cairo.h>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <unistd.h>

namespace {

class Screenshot final : public Browser::Client {
public:
    Screenshot(const char* file, int width, int height)
        : m_file(file)
        , m_width(width)
        , m_height(height)
    {
    }

    int run(const std::string& url)
    {
        m_view = Browser::View::create(*this, m_width, m_height);
        m_view->load(url);
        Browser::callOnMainAfter(120, [] {
            fprintf(stderr, "browser: the page did not load in two minutes\n");
            _exit(1);
        });
        Browser::run();
        return 1;
    }

private:
    void needsDisplay(int, int, int, int) final { }
    void stateChanged() final { }

    void loadFinished(const std::string& error) final
    {
        if (m_finished)
            return;
        m_finished = true;
        m_error = error;
        // Time for scripts that run after the load, and for the page to be painted.
        Browser::callOnMainAfter(2, [this] { save(); });
    }

    void save()
    {
        auto* surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, m_width, m_height);
        auto* context = cairo_create(surface);
        m_view->paint(context, 0, 0, m_width, m_height);
        cairo_destroy(context);
        auto status = cairo_surface_write_to_png(surface, m_file);
        cairo_surface_destroy(surface);

        auto state = m_view->state();
        printf("title \"%s\"\nurl %s\n", state.title.c_str(), state.url.c_str());
        if (!m_error.empty())
            printf("error %s\n", m_error.c_str());
        printf("screenshot %s\n", cairo_status_to_string(status));
        fflush(stdout);
        // The other processes end when their connections close.
        _exit(status == CAIRO_STATUS_SUCCESS && m_error.empty() ? 0 : 1);
    }

    const char* m_file;
    int m_width;
    int m_height;
    bool m_finished { false };
    std::string m_error;
    std::unique_ptr<Browser::View> m_view;
};

} // namespace

int main(int argc, char** argv)
{
    // The engine runs this program again for its web and network processes.
    const char* role = "browser";
    if (argc > 1 && !strcmp(argv[1], "--webkit-web"))
        role = "web";
    else if (argc > 1 && !strcmp(argv[1], "--webkit-network"))
        role = "network";
    Browser::reportCrashes(role);

    int status = Browser::runChildProcess(argc, argv);
    if (status >= 0)
        return status;

    if (argc >= 4 && !strcmp(argv[1], "--screenshot")) {
        int width = argc > 4 ? atoi(argv[4]) : 900;
        int height = argc > 5 ? atoi(argv[5]) : 600;
        Browser::initialize();
        return Screenshot(argv[3], width, height).run(Browser::addressFromInput(argv[2]));
    }

    if (argc > 2 || (argc == 2 && argv[1][0] == '-')) {
        fprintf(stderr, "usage: browser [ADDRESS]\n       browser --screenshot ADDRESS FILE.png [WIDTH HEIGHT]\n");
        return 2;
    }
    return Browser::runWindow(argc == 2 ? Browser::addressFromInput(argv[1]) : std::string());
}
