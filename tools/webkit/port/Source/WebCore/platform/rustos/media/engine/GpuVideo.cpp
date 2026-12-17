/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * The requests of /dev/gpu are words; crates/gfxabi/src/proto.rs in rust_os defines them.
 */

#include "config.h"
#include "GpuVideo.h"

#include <cairo.h>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <sys/mman.h>
#include <unistd.h>

extern "C" {
#include <libavutil/frame.h>
#include <libavutil/pixdesc.h>
}

namespace RustOSMedia {

namespace {

enum : uint32_t { RequestInfo = 1, RequestCreate = 3, RequestDestroy = 4, RequestDraw = 5 };
constexpr uint32_t drawVideo = 3;
constexpr uint32_t capabilityVideo = 32;
constexpr uint32_t layoutI420 = 0;
constexpr uint32_t layoutNV12 = 1;
constexpr uint32_t colorsBT709 = 1;
constexpr uint32_t colorsFullRange = 2;

// How many results may be in use at once (the one on screen, the next, and one to spare).
constexpr size_t maximumOutputs = 4;

struct MappingSize {
    void* data;
    size_t size;
};

const cairo_user_data_key_t mappingKey { };

void unmapSurface(void* data)
{
    auto* mapping = static_cast<MappingSize*>(data);
    munmap(mapping->data, mapping->size);
    delete mapping;
}

uint32_t aligned(uint32_t bytes)
{
    return (bytes + 63) & ~63u;
}

} // namespace

GpuVideo::~GpuVideo()
{
    stop();
}

bool GpuVideo::start()
{
    if (m_device >= 0)
        return true;
    if (m_unavailable)
        return false;
    m_unavailable = true;
    if (getenv("BROWSER_NO_GPU"))
        return false;
    int device = open("/dev/gpu", O_RDWR | O_CLOEXEC);
    if (device < 0)
        return false;
    uint32_t request = RequestInfo;
    uint32_t info[9] { };
    if (write(device, &request, sizeof(request)) != sizeof(request) || read(device, info, sizeof(info)) != sizeof(info)
        || !(info[2] & capabilityVideo)) {
        close(device);
        return false;
    }
    m_device = device;
    m_unavailable = false;
    return true;
}

void GpuVideo::stop()
{
    for (auto& output : m_outputs)
        cairo_surface_destroy(output.surface);
    m_outputs.clear();
    if (m_source.data)
        munmap(m_source.data, m_source.size);
    m_source = { };
    // Closing frees every surface the kernel holds for us.
    if (m_device >= 0)
        close(m_device);
    m_device = -1;
}

bool GpuVideo::send(const std::vector<uint32_t>& words)
{
    ssize_t bytes = words.size() * sizeof(uint32_t);
    return write(m_device, words.data(), bytes) == bytes;
}

bool GpuVideo::create(uint32_t width, uint32_t height, Mapped& mapped)
{
    // id, stride, key, size.
    uint32_t reply[6];
    if (!send({ RequestCreate, width, height }) || read(m_device, reply, sizeof(reply)) != sizeof(reply))
        return false;
    uint64_t key = reply[2] | static_cast<uint64_t>(reply[3]) << 32;
    size_t size = reply[4] | static_cast<uint64_t>(reply[5]) << 32;
    void* data = MAP_FAILED;
    int buffer = open("/dev/gpubuf", O_RDWR | O_CLOEXEC);
    if (buffer >= 0) {
        if (write(buffer, &key, sizeof(key)) == sizeof(key))
            data = mmap(nullptr, size, PROT_READ | PROT_WRITE, MAP_SHARED, buffer, 0);
        close(buffer);
    }
    if (data == MAP_FAILED) {
        destroy(reply[0]);
        return false;
    }
    mapped = { reply[0], reply[1], static_cast<uint8_t*>(data), size };
    return true;
}

void GpuVideo::destroy(uint32_t id)
{
    send({ RequestDestroy, id });
}

// A surface of this size that only we hold, made if need be.
cairo_surface_t* GpuVideo::output(int width, int height, uint32_t& id)
{
    for (size_t i = 0; i < m_outputs.size();) {
        auto& candidate = m_outputs[i];
        if (cairo_surface_get_reference_count(candidate.surface) > 1) {
            ++i;
            continue;
        }
        if (candidate.width == width && candidate.height == height) {
            id = candidate.id;
            return candidate.surface;
        }
        destroy(candidate.id);
        cairo_surface_destroy(candidate.surface);
        m_outputs.erase(m_outputs.begin() + i);
    }
    Mapped mapped;
    if (m_outputs.size() >= maximumOutputs || !create(width, height, mapped))
        return nullptr;
    cairo_surface_t* surface = cairo_image_surface_create_for_data(mapped.data, CAIRO_FORMAT_RGB24, width, height, mapped.stride);
    auto* mapping = new MappingSize { mapped.data, mapped.size };
    if (cairo_surface_status(surface) != CAIRO_STATUS_SUCCESS
        || cairo_surface_set_user_data(surface, &mappingKey, mapping, unmapSurface) != CAIRO_STATUS_SUCCESS) {
        cairo_surface_destroy(surface);
        unmapSurface(mapping);
        destroy(mapped.id);
        return nullptr;
    }
    m_outputs.push_back({ mapped.id, width, height, surface });
    id = mapped.id;
    return surface;
}

cairo_surface_t* GpuVideo::convert(const AVFrame* frame, int width, int height, bool bt709)
{
    bool planar = frame->format == AV_PIX_FMT_YUV420P || frame->format == AV_PIX_FMT_YUVJ420P;
    if ((!planar && frame->format != AV_PIX_FMT_NV12) || frame->width <= 0 || frame->height <= 0 || frame->width > 4096 || frame->height > 4096)
        return nullptr;
    if (!start())
        return nullptr;

    uint32_t chromaWidth = (frame->width + 1) / 2;
    uint32_t chromaHeight = (frame->height + 1) / 2;
    uint32_t chromaBytes = planar ? chromaWidth : chromaWidth * 2;
    uint32_t lumaStride = aligned(frame->width);
    uint32_t chromaStride = aligned(chromaBytes);
    uint32_t uOffset = lumaStride * frame->height;
    uint32_t vOffset = uOffset + chromaStride * chromaHeight;
    size_t total = planar ? vOffset + static_cast<size_t>(chromaStride) * chromaHeight : vOffset;
    if (total > m_source.size) {
        if (m_source.data) {
            munmap(m_source.data, m_source.size);
            destroy(m_source.id);
            m_source = { };
        }
        // A surface 1024 pixels wide is rows of one page.
        if (!create(1024, (total + 4095) / 4096, m_source))
            return nullptr;
    }
    auto copy = [&](uint32_t offset, uint32_t stride, int plane, uint32_t bytes, uint32_t rows) {
        for (uint32_t row = 0; row < rows; ++row)
            memcpy(m_source.data + offset + static_cast<size_t>(stride) * row, frame->data[plane] + static_cast<ptrdiff_t>(frame->linesize[plane]) * row, bytes);
    };
    copy(0, lumaStride, 0, frame->width, frame->height);
    copy(uOffset, chromaStride, 1, chromaBytes, chromaHeight);
    if (planar)
        copy(vOffset, chromaStride, 2, chromaBytes, chromaHeight);

    uint32_t target = 0;
    cairo_surface_t* surface = output(width, height, target);
    if (!surface)
        return nullptr;
    uint32_t colors = bt709 ? colorsBT709 : 0;
    if (frame->color_range == AVCOL_RANGE_JPEG || frame->format == AV_PIX_FMT_YUVJ420P)
        colors |= colorsFullRange;
    cairo_surface_flush(surface);
    if (!send({ RequestDraw, 1, drawVideo, target, m_source.id,
            0, 0, static_cast<uint32_t>(width), static_cast<uint32_t>(height),
            0, 0, static_cast<uint32_t>(frame->width), static_cast<uint32_t>(frame->height),
            static_cast<uint32_t>(frame->width), static_cast<uint32_t>(frame->height), planar ? layoutI420 : layoutNV12, colors,
            0, lumaStride, uOffset, vOffset, chromaStride })) {
        // Something is wrong that will not get better.
        stop();
        m_unavailable = true;
        return nullptr;
    }
    cairo_surface_mark_dirty(surface);
    return cairo_surface_reference(surface);
}

} // namespace RustOSMedia
