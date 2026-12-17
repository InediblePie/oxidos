/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * Packets out of an initialization segment and a piece of media that follows it, with FFmpeg's
 * demuxers reading from memory.
 */

#pragma once

#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <vector>

extern "C" {
#include <libavcodec/avcodec.h>
}

namespace RustOSMedia {

// What a decoder is opened with. One initialization segment gives one for each of its tracks, and
// every packet says which it belongs to: a change of it is a change of format.
struct CodecConfig {
    CodecConfig();
    ~CodecConfig();
    CodecConfig(const CodecConfig&) = delete;
    CodecConfig& operator=(const CodecConfig&) = delete;

    AVCodecParameters* parameters;
};

struct Track {
    // The number in the file (1 for its first stream), stable across initialization segments.
    int id { 0 };
    bool isVideo { false };
    std::string codec;
    int width { 0 };
    int height { 0 };
    std::shared_ptr<CodecConfig> config;
};

// One frame of compressed video or a run of compressed audio. Times are in units of 1/timeScale s.
struct Packet {
    int track { 0 };
    bool isVideo { false };
    bool isSync { false };
    int64_t presentationTime { 0 };
    int64_t decodeTime { 0 };
    int64_t duration { 0 };
    uint32_t timeScale { 1 };
    std::shared_ptr<AVPacket> data;
    std::shared_ptr<CodecConfig> config;

    double seconds() const { return static_cast<double>(presentationTime) / timeScale; }
    double durationSeconds() const { return static_cast<double>(duration) / timeScale; }
};

struct Demuxed {
    std::vector<Track> tracks;
    std::vector<Packet> packets;
    // Seconds, or a negative number if the file does not say.
    double duration { -1 };
};

// `media` may be empty, to learn what an initialization segment holds. `configs` of an earlier
// call for the same initialization segment are handed on to the packets, so that their decoder is
// not opened again.
bool demux(const std::vector<uint8_t>& initialization, const std::vector<uint8_t>& media, const std::vector<Track>* configs, Demuxed&);

} // namespace RustOSMedia
