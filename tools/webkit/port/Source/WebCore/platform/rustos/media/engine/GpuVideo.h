/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * Video frames converted to RGB and stretched by the graphics processor (rust_os ADR 0029).
 */

#pragma once

#include <cstddef>
#include <cstdint>
#include <vector>

typedef struct _cairo_surface cairo_surface_t;
struct AVFrame;

namespace RustOSMedia {

// One open /dev/gpu with a surface for the frame and a few for the results. Not thread safe.
class GpuVideo {
public:
    GpuVideo() = default;
    ~GpuVideo();
    GpuVideo(const GpuVideo&) = delete;
    GpuVideo& operator=(const GpuVideo&) = delete;

    // The frame as a width x height picture: a new reference to a cairo surface, whose pixels do
    // not change while anyone else holds one. Null if the hardware does not do this.
    cairo_surface_t* convert(const AVFrame*, int width, int height, bool bt709);

private:
    struct Mapped {
        uint32_t id { 0 };
        uint32_t stride { 0 };
        uint8_t* data { nullptr };
        size_t size { 0 };
    };
    struct Output {
        uint32_t id;
        int width;
        int height;
        cairo_surface_t* surface;
    };

    bool start();
    void stop();
    bool send(const std::vector<uint32_t>&);
    bool create(uint32_t width, uint32_t height, Mapped&);
    void destroy(uint32_t id);
    cairo_surface_t* output(int width, int height, uint32_t& id);

    int m_device { -1 };
    bool m_unavailable { false };
    Mapped m_source;
    std::vector<Output> m_outputs;
};

} // namespace RustOSMedia
