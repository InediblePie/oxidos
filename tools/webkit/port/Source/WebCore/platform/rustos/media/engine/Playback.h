/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 *
 * Playing packets: a decoder thread for the pictures, one for the sound, and the clock that they
 * and the page read. The sound sets the clock, from what /dev/audio says has been heard.
 */

#pragma once

#include "Demuxer.h"

#include <string>
#include <atomic>
#include <condition_variable>
#include <deque>
#include <mutex>
#include <set>
#include <thread>

extern "C" {
#include <libavutil/frame.h>
}

struct SwrContext;

namespace RustOSMedia {

// The position in the media, in seconds.
class Clock {
public:
    double now();
    void setPlaying(bool);
    void setRate(double);
    double rate();
    // Nothing to play at the present time: stand still until there is.
    void setStalled(bool);
    void seek(double time);
    // From the sound: what is being heard, and how far what has been sent to the device reaches.
    // The clock does not run past that end.
    void setAudio(double heard, double end);
    // There is no more sound to follow: run by the machine's clock.
    void releaseAudio();

private:
    double nowLocked();
    static double monotonic();

    std::mutex m_lock;
    double m_time { 0 };
    double m_anchor { 0 };
    double m_limit { -1 };
    double m_rate { 1 };
    bool m_playing { false };
    bool m_stalled { false };
};

class VideoPipeline {
public:
    VideoPipeline();
    ~VideoPipeline();

    // `shown` is false for frames that are only decoded for the ones that follow.
    void push(const Packet&, bool shown);
    void flush();
    void endOfStream();
    // Seconds of compressed video waiting to be decoded.
    double queuedSeconds();
    // Make the frame for `time` the current one. True if that is another than before.
    bool advance(double time);
    // A reference to the current frame (the caller frees it), or null.
    AVFrame* currentFrame();
    // Changes when the current frame does, so that a converted picture can be kept.
    uint64_t serial();
    unsigned decodedFrames() const { return m_decoded; }
    unsigned droppedFrames() const { return m_dropped; }
    // Where the decoder is and what it holds, for the statistics.
    std::string describe(double time);

private:
    struct Frame {
        double time;
        AVFrame* frame;
    };
    struct Input {
        Packet packet;
        bool shown;
    };
    void run();
    void clearLocked();
    bool open(const std::shared_ptr<CodecConfig>&);
    void receive(uint64_t generation);

    std::mutex m_lock;
    std::condition_variable m_wake;
    std::deque<Input> m_input;
    double m_inputSeconds { 0 };
    std::deque<Frame> m_frames;
    std::set<int64_t> m_hidden;
    AVFrame* m_current { nullptr };
    uint64_t m_serial { 0 };
    uint64_t m_generation { 0 };
    // Nothing has been shown since the start or a seek.
    bool m_fresh { true };
    bool m_drain { false };
    bool m_quit { false };
    std::atomic<unsigned> m_decoded { 0 };
    std::atomic<unsigned> m_dropped { 0 };
    std::atomic<const char*> m_stage { "starting" };

    // The thread's own.
    AVCodecContext* m_codec { nullptr };
    std::shared_ptr<CodecConfig> m_config;

    std::thread m_thread;
};

class AudioPipeline {
public:
    explicit AudioPipeline(Clock&);
    ~AudioPipeline();

    void push(const Packet&);
    // Start over at `time`: sound before it is skipped.
    void flush(double time);
    void endOfStream();
    double queuedSeconds();
    void setPlaying(bool);
    void setVolume(double);
    void setMuted(bool);
    void setRate(double);
    unsigned decodedBytes() const { return m_bytes; }

private:
    void run();
    bool open(const std::shared_ptr<CodecConfig>&);
    void openDevice();
    void closeDevice();
    void updateClock();
    bool waitForRoom();
    void play(AVFrame*, uint64_t generation);

    Clock& m_clock;
    std::mutex m_lock;
    std::condition_variable m_wake;
    std::deque<Packet> m_input;
    double m_inputSeconds { 0 };
    uint64_t m_generation { 1 };
    double m_start { 0 };
    bool m_playing { false };
    bool m_ended { false };
    bool m_quit { false };
    std::atomic<double> m_volume { 1 };
    std::atomic<bool> m_muted { false };
    std::atomic<double> m_rate { 1 };
    std::atomic<unsigned> m_bytes { 0 };

    // The thread's own.
    AVCodecContext* m_codec { nullptr };
    std::shared_ptr<CodecConfig> m_config;
    SwrContext* m_resampler { nullptr };
    int m_resamplerRate { 0 };
    double m_resamplerSpeed { 1 };
    int m_device { -1 };
    uint64_t m_seenGeneration { 0 };
    // The media time of the first frame written to the device, and how far writing has come.
    double m_base { 0 };
    double m_end { 0 };
    uint64_t m_written { 0 };
    double m_speed { 1 };

    std::thread m_thread;
};

} // namespace RustOSMedia
