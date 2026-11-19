// C++ runtime test (libc++, libc++abi, libunwind on rlibc). Prints "cxxtest ok" on success.
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <map>
#include <memory>
#include <stdexcept>
#include <string>
#include <thread>
#include <atomic>
#include <vector>

static int g_ctor_ran;
static int g_dtor_count;
struct Global {
    Global() { g_ctor_ran = 42; }
    ~Global() { std::puts("global destructor ran"); }
} g_global;

struct Base {
    virtual ~Base() {}
    virtual int id() const { return 1; }
};
struct Derived : Base {
    int id() const override { return 2; }
};

struct Guard {
    ~Guard() { g_dtor_count++; }
};

struct MyError : std::runtime_error {
    int code;
    MyError(const char *m, int c) : std::runtime_error(m), code(c) {}
};

[[gnu::noinline]] static int thrower(int depth) {
    Guard g;
    if (depth == 0) throw MyError("deep error", 7);
    return thrower(depth - 1) + 1;
}

static thread_local int tl_counter = 100;

static int failures;
#define CHECK(c) do { if (!(c)) { std::printf("FAILED line %d: %s\n", __LINE__, #c); failures++; } } while (0)

int main(int argc, char **argv) {
    CHECK(g_ctor_ran == 42);

    // containers and strings
    std::vector<int> v;
    for (int i = 0; i < 1000; i++) v.push_back(i * i);
    CHECK(v.size() == 1000 && v[999] == 998001);
    std::map<std::string, int> m;
    m["alpha"] = 1; m["beta"] = 2; m["gamma"] = 3;
    CHECK(m.size() == 3 && m.at("beta") == 2);
    std::string s = "hello";
    s += ", world";
    CHECK(s == "hello, world" && s.find("world") == 7);
    auto up = std::make_unique<Derived>();
    Base *b = up.get();
    CHECK(b->id() == 2);
    CHECK(dynamic_cast<Derived *>(b) != nullptr);
    Base plain;
    CHECK(dynamic_cast<Derived *>(&plain) == nullptr);
    std::function<int(int)> f = [&](int x) { return x + (int)v.size(); };
    CHECK(f(5) == 1005);

    // exceptions across frames, destructors run during unwinding
    try {
        thrower(5);
        CHECK(false);
    } catch (const MyError &e) {
        CHECK(e.code == 7);
        CHECK(std::string(e.what()) == "deep error");
    }
    CHECK(g_dtor_count == 6);
    try {
        try { throw std::out_of_range("inner"); }
        catch (const std::exception &e) { throw; }
    } catch (const std::logic_error &e) {
        CHECK(std::string(e.what()) == "inner");
    }
    try { throw 42; } catch (int x) { CHECK(x == 42); }
    try { throw std::string("str"); } catch (...) { CHECK(true); }
    try { std::vector<int> e; (void)e.at(3); CHECK(false); } catch (const std::out_of_range &) {}
    try { (void)std::stoi("nope"); CHECK(false); } catch (const std::invalid_argument &) {}
    try { volatile size_t huge = (size_t)1 << 62; char *volatile p = new char[huge]; (void)p; CHECK(false); } catch (const std::bad_alloc &) {}

    // threads, thread_local
    std::atomic<int> sum{0};
    std::vector<std::thread> ts;
    for (int i = 0; i < 4; i++)
        ts.emplace_back([&sum, i] { tl_counter += i; sum += tl_counter; });
    for (auto &t : ts) t.join();
    CHECK(sum == 4 * 100 + 6);
    CHECK(tl_counter == 100);

    if (failures == 0) std::printf("cxxtest ok (argc=%d)\n", argc);
    return failures ? 1 : 3;
}
