/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "Demuxer.h"

#include <algorithm>
#include <cstring>
#include <map>

extern "C" {
#include <libavformat/avformat.h>
}

namespace RustOSMedia {

CodecConfig::CodecConfig()
    : parameters(avcodec_parameters_alloc())
{
}

CodecConfig::~CodecConfig()
{
    avcodec_parameters_free(&parameters);
}

namespace {

// The two pieces read as one file.
struct Source {
    const std::vector<uint8_t>& first;
    const std::vector<uint8_t>& second;
    int64_t at { 0 };

    int64_t size() const { return first.size() + second.size(); }

    static int read(void* opaque, uint8_t* into, int wanted)
    {
        auto& source = *static_cast<Source*>(opaque);
        int done = 0;
        while (done < wanted && source.at < source.size()) {
            bool inFirst = source.at < static_cast<int64_t>(source.first.size());
            auto& part = inFirst ? source.first : source.second;
            size_t offset = inFirst ? source.at : source.at - source.first.size();
            int n = std::min<int64_t>(wanted - done, part.size() - offset);
            std::memcpy(into + done, part.data() + offset, n);
            done += n;
            source.at += n;
        }
        return done ? done : AVERROR_EOF;
    }

    static int64_t seek(void* opaque, int64_t offset, int whence)
    {
        auto& source = *static_cast<Source*>(opaque);
        if (whence == AVSEEK_SIZE)
            return source.size();
        int64_t base = whence == SEEK_CUR ? source.at : whence == SEEK_END ? source.size() : 0;
        if (base + offset < 0)
            return AVERROR(EINVAL);
        source.at = base + offset;
        return source.at;
    }
};

// A Cluster at time zero with no blocks in it.
const std::vector<uint8_t> emptyCluster { 0x1F, 0x43, 0xB6, 0x75, 0x83, 0xE7, 0x81, 0x00 };

} // namespace

bool demux(const std::vector<uint8_t>& initialization, const std::vector<uint8_t>& media, const std::vector<Track>* configs, Demuxed& result)
{
    // A WebM initialization segment ends where the first Cluster would be, and FFmpeg takes a
    // file that ends there for a broken one.
    bool isWebM = initialization.size() >= 4 && !std::memcmp(initialization.data(), "\x1A\x45\xDF\xA3", 4);
    Source source { initialization, media.empty() && isWebM ? emptyCluster : media };
    constexpr int bufferSize = 32 * 1024;
    auto* buffer = static_cast<uint8_t*>(av_malloc(bufferSize));
    AVIOContext* io = avio_alloc_context(buffer, bufferSize, 0, &source, Source::read, nullptr, Source::seek);
    AVFormatContext* format = avformat_alloc_context();
    format->pb = io;
    format->flags |= AVFMT_FLAG_CUSTOM_IO;

    auto finish = [&](bool understood) {
        avformat_close_input(&format);
        av_freep(&io->buffer);
        avio_context_free(&io);
        return understood;
    };
    // (On failure avformat_open_input frees the context and clears the pointer.)
    if (avformat_open_input(&format, nullptr, nullptr, nullptr) < 0)
        return finish(false);

    if (format->duration != AV_NOPTS_VALUE && format->duration > 0)
        result.duration = static_cast<double>(format->duration) / AV_TIME_BASE;

    std::map<int, size_t> trackOfStream;
    for (unsigned i = 0; i < format->nb_streams; ++i) {
        AVCodecParameters* parameters = format->streams[i]->codecpar;
        if (parameters->codec_type != AVMEDIA_TYPE_VIDEO && parameters->codec_type != AVMEDIA_TYPE_AUDIO)
            continue;
        Track track;
        track.id = i + 1;
        track.isVideo = parameters->codec_type == AVMEDIA_TYPE_VIDEO;
        track.codec = avcodec_get_name(parameters->codec_id);
        track.width = parameters->width;
        track.height = parameters->height;
        if (configs) {
            for (auto& known : *configs) {
                if (known.id == track.id)
                    track.config = known.config;
            }
        }
        if (!track.config) {
            track.config = std::make_shared<CodecConfig>();
            if (avcodec_parameters_copy(track.config->parameters, parameters) < 0)
                return finish(false);
        }
        trackOfStream[i] = result.tracks.size();
        result.tracks.push_back(std::move(track));
    }
    if (result.tracks.empty())
        return finish(false);
    if (media.empty())
        return finish(true);

    AVPacket* packet = av_packet_alloc();
    while (av_read_frame(format, packet) >= 0) {
        auto found = trackOfStream.find(packet->stream_index);
        if (found == trackOfStream.end() || (packet->pts == AV_NOPTS_VALUE && packet->dts == AV_NOPTS_VALUE)) {
            av_packet_unref(packet);
            continue;
        }
        const Track& track = result.tracks[found->second];
        AVRational base = format->streams[packet->stream_index]->time_base;
        Packet out;
        out.track = track.id;
        out.isVideo = track.isVideo;
        out.isSync = packet->flags & AV_PKT_FLAG_KEY;
        out.timeScale = base.den;
        out.presentationTime = (packet->pts != AV_NOPTS_VALUE ? packet->pts : packet->dts) * base.num;
        out.decodeTime = (packet->dts != AV_NOPTS_VALUE ? packet->dts : packet->pts) * base.num;
        out.duration = packet->duration * base.num;
        out.config = track.config;
        out.data = std::shared_ptr<AVPacket>(av_packet_clone(packet), [](AVPacket* p) { av_packet_free(&p); });
        // The decoders are told times in microseconds.
        if (out.data) {
            av_packet_rescale_ts(out.data.get(), base, AV_TIME_BASE_Q);
            // The demuxer is opened anew for every piece and may take each one's first packet
            // for the first of the stream, telling the decoder to drop its start-up samples
            // there. That is only true at the start.
            size_t size = 0;
            uint8_t* skip = av_packet_get_side_data(out.data.get(), AV_PKT_DATA_SKIP_SAMPLES, &size);
            if (skip && size >= 4 && out.seconds() > 0.001)
                std::memset(skip, 0, 4);
        }
        av_packet_unref(packet);
        if (out.data)
            result.packets.push_back(std::move(out));
    }
    av_packet_free(&packet);

    // WebM says how long few of its frames are, and a source buffer needs it of every one: the
    // distance to the next frame of the track, and for the last one that of the frame before.
    for (auto& track : result.tracks) {
        Packet* previous = nullptr;
        int64_t step = 0;
        for (auto& p : result.packets) {
            if (p.track != track.id)
                continue;
            if (previous) {
                if (previous->duration <= 0 && p.presentationTime > previous->presentationTime)
                    previous->duration = p.presentationTime - previous->presentationTime;
                if (previous->duration > 0)
                    step = previous->duration;
            }
            previous = &p;
        }
        if (previous && previous->duration <= 0) {
            // With nothing to go by: a thirtieth of a second of pictures, 20 ms of sound.
            previous->duration = step ? step : previous->timeScale / (track.isVideo ? 30 : 50);
        }
    }
    return finish(true);
}

} // namespace RustOSMedia
