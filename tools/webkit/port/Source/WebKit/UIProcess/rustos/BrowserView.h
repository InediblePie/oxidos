/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * What a window program needs of the engine, without any of WebKit's types: one web page that
 * is loaded, painted and given input. Everything here is called on the main thread.
 */

#pragma once

#include <cstdint>
#include <functional>
#include <memory>
#include <string>

typedef struct _cairo cairo_t;

namespace Browser {

enum class Cursor { Arrow, Hand, Text };
enum class MouseType { Move, Down, Up };
enum class MouseButton { None, Left, Middle, Right };

enum Modifier : unsigned {
    ShiftModifier = 1,
    ControlModifier = 2,
    AltModifier = 4,
};

struct Key {
    // A Windows virtual key code (what `KeyboardEvent.keyCode` reports), 0 if the key has none.
    int code { 0 };
    // The Unicode character the key types, 0 if it types none.
    char32_t character { 0 };
    unsigned modifiers { 0 };
};

struct State {
    std::string title;
    std::string url;
    bool loading { false };
    bool canGoBack { false };
    bool canGoForward { false };
    double progress { 0 };
};

// A page's history and its place in it, kept while there is no view for it.
class SavedState {
public:
    virtual ~SavedState() = default;
    // The address it was at (or was going to), empty if it had none.
    std::string url;
};

class Client {
public:
    virtual ~Client() = default;
    virtual void needsDisplay(int x, int y, int width, int height) = 0;
    virtual void stateChanged() = 0;
    virtual void cursorChanged(Cursor) { }
    // An element of the page is to have the whole screen, or no longer is.
    virtual void fullScreenChanged(bool) { }
    // The main resource has been loaded and laid out, or `error` says why it was not.
    virtual void loadFinished(const std::string& error) { }
    // The page wants `url` in a window of its own (a link with a target, `window.open`); empty
    // for a blank one.
    virtual void openInNewTab(const std::string& url) { }
    // The page's process is gone though the view still lives: it crashed, or was ended for
    // lack of memory. Called from within the engine: do not destroy the view here.
    virtual void processEnded() { }
};

class View {
public:
    static std::unique_ptr<View> create(Client&, int width, int height);
    virtual ~View() = default;

    virtual void resize(int width, int height) = 0;
    virtual void setFocused(bool) = 0;
    // Draws the given part of the page; the context's origin is the page's top left corner.
    virtual void paint(cairo_t*, int x, int y, int width, int height) = 0;
    // What shows where the page has not been drawn yet (after a resize): white, or black in full
    // screen, where a white flash would be the first thing seen.
    virtual void setBackdropBlack(bool) = 0;
    // A page that is not shown (another tab's) stops painting and its timers slow down.
    virtual void setVisible(bool) = 0;

    virtual void load(const std::string& url) = 0;
    // Shows a page made of this HTML, whose address is `about:blank`.
    virtual void loadHTML(const std::string& html) = 0;
    virtual void goBack() = 0;
    virtual void goForward() = 0;
    virtual void reload() = 0;
    virtual void stop() = 0;
    virtual State state() const = 0;

    // Positions are relative to the page. `buttons` is the set of buttons held after the
    // event, with bit 0 for the left one, bit 1 the right one and bit 2 the middle one.
    virtual void mouse(MouseType, MouseButton, unsigned buttons, int x, int y, int clickCount, unsigned modifiers) = 0;
    // Positive `deltaY` moves towards the end of the page.
    virtual void wheel(int x, int y, float deltaX, float deltaY) = 0;
    // A key pressed and released.
    virtual void key(const Key&) = 0;
    // Ask the page to give up the whole screen.
    virtual void exitFullScreen() = 0;
    virtual bool isPlayingAudio() const = 0;
    virtual std::unique_ptr<SavedState> save() const = 0;
    // For a new view: takes over the history and loads the page it was on.
    virtual void restore(std::unique_ptr<SavedState>) = 0;
};

// The engine runs its web and network processes from this same program: call this first in
// `main`. It returns the exit status if this process is one of them, -1 otherwise.
int runChildProcess(int argc, char** argv);

// Drops what the engine keeps only to be quicker (pages kept for going back).
void releaseCachedMemory();

// Sets up the main thread's run loop. Call once, before `View::create`.
void initialize();
void run();
void quit();
// May be called from any thread.
void callOnMain(std::function<void()>);
void callOnMainAfter(double seconds, std::function<void()>);

} // namespace Browser
