/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "Playback.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstring>
#include <fcntl.h>
#include <unistd.h>
#include <vector>

extern "C" {
#include <libavutil/opt.h>
#include <libswresample/swresample.h>
}

namespace RustOSMedia {

namespace {

// What /dev/audio takes (rust_os crates/sound).
constexpr int deviceRate = 48000;
constexpr int deviceFrameBytes = 4;
// How much is written ahead of what is heard: the delay of a pause or of a new volume.
constexpr uint64_t lead = deviceRate / 10;
// Decoded pictures held ready.
constexpr size_t framesAhead = 6;

struct DeviceStatus {
    uint64_t written;
    uint64_t played;
    uint64_t space;
    uint32_t rate;
    uint32_t channels;
};

double secondsOf(const AVFrame* frame)
{
    int64_t time = frame->best_effort_timestamp != AV_NOPTS_VALUE ? frame->best_effort_timestamp : frame->pts;
    return time == AV_NOPTS_VALUE ? 0 : time / 1e6;
}

AVCodecContext* openDecoder(const CodecConfig& config, int threads)
{
    const AVCodec* codec = avcodec_find_decoder(config.parameters->codec_id);
    if (!codec)
        return nullptr;
    AVCodecContext* context = avcodec_alloc_context3(codec);
    if (!context)
        return nullptr;
    context->pkt_timebase = AV_TIME_BASE_Q;
    context->thread_count = threads;
    if (avcodec_parameters_to_context(context, config.parameters) < 0 || avcodec_open2(context, codec, nullptr) < 0)
        avcodec_free_context(&context);
    return context;
}

} // namespace

double Clock::monotonic()
{
    return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
}

double Clock::nowLocked()
{
    if (!m_playing || m_stalled)
        return m_time;
    double time = m_time + (monotonic() - m_anchor) * m_rate;
    return m_limit >= 0 ? std::min(time, std::max(m_limit, m_time)) : time;
}

double Clock::now()
{
    std::lock_guard lock(m_lock);
    return nowLocked();
}

void Clock::setPlaying(bool playing)
{
    std::lock_guard lock(m_lock);
    m_time = nowLocked();
    m_anchor = monotonic();
    m_playing = playing;
}

void Clock::setStalled(bool stalled)
{
    std::lock_guard lock(m_lock);
    m_time = nowLocked();
    m_anchor = monotonic();
    m_stalled = stalled;
}

void Clock::setRate(double rate)
{
    std::lock_guard lock(m_lock);
    m_time = nowLocked();
    m_anchor = monotonic();
    m_rate = rate;
}

double Clock::rate()
{
    std::lock_guard lock(m_lock);
    return m_rate;
}

void Clock::seek(double time)
{
    std::lock_guard lock(m_lock);
    m_time = time;
    m_anchor = monotonic();
    m_limit = -1;
}

void Clock::setAudio(double heard, double end)
{
    std::lock_guard lock(m_lock);
    double current = nowLocked();
    // Small steps backwards are the measurement's, not the sound's.
    m_time = heard < current && current - heard < 0.05 ? current : heard;
    m_anchor = monotonic();
    m_limit = end;
}

void Clock::releaseAudio()
{
    std::lock_guard lock(m_lock);
    m_limit = -1;
}

VideoPipeline::VideoPipeline()
    : m_thread([this] { run(); })
{
}

VideoPipeline::~VideoPipeline()
{
    {
        std::lock_guard lock(m_lock);
        m_quit = true;
    }
    m_wake.notify_all();
    m_thread.join();
    clearLocked();
    av_frame_free(&m_current);
    avcodec_free_context(&m_codec);
}

void VideoPipeline::clearLocked()
{
    for (auto& frame : m_frames)
        av_frame_free(&frame.frame);
    m_frames.clear();
    m_input.clear();
    m_hidden.clear();
    m_inputSeconds = 0;
}

void VideoPipeline::push(const Packet& packet, bool shown)
{
    {
        std::lock_guard lock(m_lock);
        m_input.push_back({ packet, shown });
        m_inputSeconds += packet.durationSeconds();
        m_drain = false;
    }
    m_wake.notify_all();
}

void VideoPipeline::flush()
{
    {
        std::lock_guard lock(m_lock);
        clearLocked();
        // The picture stays on the screen until there is a new one.
        ++m_generation;
        m_fresh = true;
        m_drain = false;
    }
    m_wake.notify_all();
}

void VideoPipeline::endOfStream()
{
    {
        std::lock_guard lock(m_lock);
        m_drain = true;
    }
    m_wake.notify_all();
}

double VideoPipeline::queuedSeconds()
{
    std::lock_guard lock(m_lock);
    return m_inputSeconds;
}

bool VideoPipeline::advance(double time)
{
    bool changed = false;
    {
        std::lock_guard lock(m_lock);
        while (!m_frames.empty()) {
            Frame frame = m_frames.front();
            bool due = frame.time <= time + 0.004;
            // After a seek the first frame near the new place is shown, even a little early.
            if (!due && !(m_fresh && frame.time <= time + 0.2))
                break;
            m_fresh = false;
            if (changed)
                ++m_dropped;
            av_frame_free(&m_current);
            m_current = frame.frame;
            m_frames.pop_front();
            changed = true;
        }
        if (changed)
            ++m_serial;
    }
    if (changed)
        m_wake.notify_all();
    return changed;
}

AVFrame* VideoPipeline::currentFrame()
{
    std::lock_guard lock(m_lock);
    return m_current ? av_frame_clone(m_current) : nullptr;
}

uint64_t VideoPipeline::serial()
{
    std::lock_guard lock(m_lock);
    return m_serial;
}

std::string VideoPipeline::describe(double time)
{
    std::lock_guard lock(m_lock);
    char text[200];
    snprintf(text, sizeof(text), "decoder %s, %zu packets in, %zu frames out (first %+.3f s from now), %zu hidden",
        m_stage.load(), m_input.size(), m_frames.size(), m_frames.empty() ? 0.0 : m_frames.front().time - time, m_hidden.size());
    return text;
}

bool VideoPipeline::open(const std::shared_ptr<CodecConfig>& config)
{
    avcodec_free_context(&m_codec);
    m_config = config;
    unsigned processors = std::thread::hardware_concurrency();
    m_codec = openDecoder(*config, std::clamp(processors, 1u, 4u));
    return m_codec;
}

// Take what the decoder has ready. The lock is not held on entry.
void VideoPipeline::receive(uint64_t generation)
{
    if (!m_codec)
        return;
    while (true) {
        AVFrame* frame = av_frame_alloc();
        if (avcodec_receive_frame(m_codec, frame) < 0) {
            av_frame_free(&frame);
            return;
        }
        ++m_decoded;
        double time = secondsOf(frame);
        std::unique_lock lock(m_lock);
        int64_t key = std::llround(time * 1e6);
        if (generation != m_generation || m_hidden.erase(key)) {
            av_frame_free(&frame);
            continue;
        }
        // Frames leave the decoder in the order they are shown in.
        m_frames.push_back({ time, frame });
    }
}

void VideoPipeline::run()
{
    uint64_t generation = 0;
    bool drained = false;
    while (true) {
        std::unique_lock lock(m_lock);
        m_stage = "waiting";
        m_wake.wait(lock, [&] {
            return m_quit || generation != m_generation || (m_frames.size() < framesAhead && (!m_input.empty() || (m_drain && !drained)));
        });
        if (m_quit)
            return;
        if (generation != m_generation) {
            generation = m_generation;
            drained = false;
            lock.unlock();
            if (m_codec)
                avcodec_flush_buffers(m_codec);
            continue;
        }
        if (m_input.empty()) {
            lock.unlock();
            // No more is coming: the decoder gives up what it holds back.
            if (m_codec && avcodec_send_packet(m_codec, nullptr) >= 0) {
                receive(generation);
                avcodec_flush_buffers(m_codec);
            }
            drained = true;
            continue;
        }
        Input input = std::move(m_input.front());
        m_input.pop_front();
        m_inputSeconds -= input.packet.durationSeconds();
        if (!input.shown)
            m_hidden.insert(std::llround(input.packet.seconds() * 1e6));
        lock.unlock();

        drained = false;
        if (input.packet.config != m_config) {
            m_stage = "opening";
            if (m_codec && avcodec_send_packet(m_codec, nullptr) >= 0)
                receive(generation);
            open(input.packet.config);
        }
        if (!m_codec)
            continue;
        m_stage = "decoding";
        // A refusal means output has to be taken first; anything else is a packet to skip.
        if (avcodec_send_packet(m_codec, input.packet.data.get()) == AVERROR(EAGAIN)) {
            receive(generation);
            avcodec_send_packet(m_codec, input.packet.data.get());
        }
        receive(generation);
    }
}

AudioPipeline::AudioPipeline(Clock& clock)
    : m_clock(clock)
    , m_thread([this] { run(); })
{
}

AudioPipeline::~AudioPipeline()
{
    {
        std::lock_guard lock(m_lock);
        m_quit = true;
    }
    m_wake.notify_all();
    m_thread.join();
    closeDevice();
    swr_free(&m_resampler);
    avcodec_free_context(&m_codec);
}

void AudioPipeline::push(const Packet& packet)
{
    {
        std::lock_guard lock(m_lock);
        m_input.push_back(packet);
        m_inputSeconds += packet.durationSeconds();
        m_ended = false;
    }
    m_wake.notify_all();
}

void AudioPipeline::flush(double time)
{
    {
        std::lock_guard lock(m_lock);
        m_input.clear();
        m_inputSeconds = 0;
        m_start = time;
        m_ended = false;
        ++m_generation;
    }
    m_wake.notify_all();
}

void AudioPipeline::endOfStream()
{
    {
        std::lock_guard lock(m_lock);
        m_ended = true;
    }
    m_wake.notify_all();
}

double AudioPipeline::queuedSeconds()
{
    std::lock_guard lock(m_lock);
    return m_inputSeconds;
}

void AudioPipeline::setPlaying(bool playing)
{
    {
        std::lock_guard lock(m_lock);
        m_playing = playing;
    }
    m_wake.notify_all();
}

void AudioPipeline::setVolume(double volume) { m_volume = std::clamp(volume, 0.0, 1.0); }
void AudioPipeline::setMuted(bool muted) { m_muted = muted; }
void AudioPipeline::setRate(double rate) { m_rate = rate > 0 ? std::clamp(rate, 0.25, 4.0) : 1; }

void AudioPipeline::openDevice()
{
    if (m_device < 0)
        m_device = ::open("/dev/audio", O_RDWR | O_CLOEXEC);
    m_written = 0;
}

void AudioPipeline::closeDevice()
{
    if (m_device >= 0)
        ::close(m_device);
    m_device = -1;
    m_written = 0;
}

void AudioPipeline::updateClock()
{
    if (m_device < 0 || !m_written)
        return;
    DeviceStatus status;
    if (::read(m_device, &status, sizeof(status)) != sizeof(status))
        return;
    double heard = m_base + static_cast<double>(status.played) / deviceRate * m_speed;
    // Once flush() has returned, what the device still plays must not move the clock: a seek
    // has put it somewhere else.
    std::lock_guard lock(m_lock);
    if (m_generation != m_seenGeneration)
        return;
    m_clock.setAudio(std::min(heard, m_end), m_end);
}

// False if what is being written has been overtaken (a seek, or the end).
bool AudioPipeline::waitForRoom()
{
    while (true) {
        DeviceStatus status;
        if (::read(m_device, &status, sizeof(status)) != sizeof(status) || status.written - std::min(status.played, status.written) < lead)
            return true;
        updateClock();
        std::unique_lock lock(m_lock);
        if (m_quit || m_generation != m_seenGeneration)
            return false;
        m_wake.wait_for(lock, std::chrono::milliseconds(10));
    }
}

bool AudioPipeline::open(const std::shared_ptr<CodecConfig>& config)
{
    avcodec_free_context(&m_codec);
    swr_free(&m_resampler);
    m_config = config;
    m_codec = openDecoder(*config, 1);
    return m_codec;
}

void AudioPipeline::play(AVFrame* frame, uint64_t generation)
{
    double speed = m_rate;
    if (!m_resampler || m_resamplerRate != frame->sample_rate || m_resamplerSpeed != speed) {
        swr_free(&m_resampler);
        AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
        // Another rate of playing is another rate of sampling, with the pitch that goes with it.
        if (swr_alloc_set_opts2(&m_resampler, &stereo, AV_SAMPLE_FMT_S16, std::lround(deviceRate / speed), &frame->ch_layout,
                static_cast<AVSampleFormat>(frame->format), frame->sample_rate, 0, nullptr) < 0
            || swr_init(m_resampler) < 0) {
            swr_free(&m_resampler);
            return;
        }
        m_resamplerRate = frame->sample_rate;
        m_resamplerSpeed = speed;
    }
    int room = swr_get_out_samples(m_resampler, frame->nb_samples);
    if (room <= 0)
        return;
    std::vector<int16_t> samples(static_cast<size_t>(room) * 2);
    auto* out = reinterpret_cast<uint8_t*>(samples.data());
    int count = swr_convert(m_resampler, &out, room, const_cast<const uint8_t**>(frame->extended_data), frame->nb_samples);
    if (count <= 0)
        return;

    double time = secondsOf(frame);
    double start;
    {
        std::lock_guard lock(m_lock);
        if (generation != m_generation)
            return;
        start = m_start;
    }
    // Leave out what lies before the place that was asked for.
    int skip = time < start ? static_cast<int>(std::min<double>(count, (start - time) / speed * deviceRate)) : 0;
    if (skip >= count)
        return;
    time += static_cast<double>(skip) / deviceRate * speed;

    double volume = m_muted ? 0 : m_volume.load();
    int gain = std::lround(volume * volume * 65536);
    for (size_t i = skip * 2; i < static_cast<size_t>(count) * 2; ++i)
        samples[i] = static_cast<int16_t>((static_cast<int64_t>(samples[i]) * gain) >> 16);

    // Until the sound starts the pictures wait for it: opening the device can take a while (the
    // first time it sets up the hardware), and a clock that ran on would jump back afterwards.
    if (!m_written) {
        std::lock_guard lock(m_lock);
        if (generation == m_generation && time < m_clock.now() + 0.2)
            m_clock.setAudio(time, time);
    }
    if (m_device < 0 || (m_written && speed != m_speed)) {
        closeDevice();
        openDevice();
    }
    if (m_device < 0) {
        m_clock.releaseAudio();
        return;
    }
    if (!waitForRoom())
        return;
    if (!m_written) {
        m_base = time;
        m_speed = speed;
    }
    size_t bytes = static_cast<size_t>(count - skip) * deviceFrameBytes;
    const char* from = reinterpret_cast<const char*>(samples.data() + skip * 2);
    while (bytes) {
        ssize_t n = ::write(m_device, from, bytes);
        if (n <= 0) {
            // No sound hardware: the clock runs without it.
            closeDevice();
            m_clock.releaseAudio();
            return;
        }
        from += n;
        bytes -= n;
    }
    m_written += count - skip;
    m_end = m_base + static_cast<double>(m_written) / deviceRate * m_speed;
    updateClock();
}

void AudioPipeline::run()
{
    AVFrame* frame = av_frame_alloc();
    while (true) {
        std::unique_lock lock(m_lock);
        if (m_quit)
            break;
        if (m_seenGeneration != m_generation) {
            m_seenGeneration = m_generation;
            lock.unlock();
            // What the device still holds belongs to the old place.
            closeDevice();
            swr_free(&m_resampler);
            if (m_codec)
                avcodec_flush_buffers(m_codec);
            continue;
        }
        if (!m_playing || m_input.empty()) {
            bool ended = m_ended && m_input.empty();
            bool playing = m_playing;
            m_wake.wait_for(lock, std::chrono::milliseconds(playing ? 10 : 100));
            lock.unlock();
            updateClock();
            // Once the last of the sound has been heard the pictures carry on without it. The
            // device is given back, or it would go on holding the clock at its last frame.
            if (ended && playing && m_clock.now() >= m_end - 0.01) {
                closeDevice();
                m_clock.releaseAudio();
            }
            continue;
        }
        Packet packet = std::move(m_input.front());
        m_input.pop_front();
        m_inputSeconds -= packet.durationSeconds();
        uint64_t generation = m_generation;
        lock.unlock();

        if (packet.config != m_config)
            open(packet.config);
        if (!m_codec || avcodec_send_packet(m_codec, packet.data.get()) < 0)
            continue;
        m_bytes += packet.data->size;
        while (!avcodec_receive_frame(m_codec, frame)) {
            play(frame, generation);
            av_frame_unref(frame);
        }
    }
    av_frame_free(&frame);
}

} // namespace RustOSMedia
